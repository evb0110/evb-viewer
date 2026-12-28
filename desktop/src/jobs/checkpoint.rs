//! Resumable job checkpoints (section 10.3). A long job runs in a slot keyed
//! by its options and inputs, so a retry after a crash or an interruption
//! resumes from what the engine left there. A slot is resumed only when its
//! record matches the key and the engine that wrote it; any other content
//! is stale scratch and is cleared before the attempt starts.
//!
//! `CheckpointStore` is the seam for M12: the store can back it later with
//! its own records. `DirCheckpoints` keeps the BASE layout, one directory
//! per key under `engine-checkpoints`.
pub(crate) mod waiting;
use super::scratch::{OWNER_FILE, clear, lock_owner, private_dir, release};
use crate::store::witness;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

/// The bytes read from each end of an input for its fingerprint, as at BASE.
const SAMPLE_BYTES: u64 = 64 * 1024;
/// The record that makes a slot resumable.
pub(super) const RETIRED: &str = ".evb-retired";
const RECORD_FILE: &str = ".evb-checkpoint.json";
/// The directory name of the slots, as at BASE.
pub const CHECKPOINTS_DIR: &str = "engine-checkpoints";
/// Slots untouched this long are swept, as at BASE.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What a checkpoint must match to be resumed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    /// SHA-256 of the canonical job and an input sample, hex.
    pub key: String,
    /// The engine build that writes the checkpoint.
    pub engine: String,
}

/// A claimed slot. `resumed` tells the attempt it starts from a checkpoint.
pub struct Slot {
    pub dir: PathBuf,
    pub resumed: bool,
    owner: Option<File>,
}

/// Where checkpoints live. One claim holds a slot until it is settled.
pub trait CheckpointStore: Send + Sync {
    /// Claims the slot for `identity` for one attempt. `None` when another
    /// attempt, in this process or another instance, holds it: that job
    /// then runs from fresh scratch instead of sharing the slot.
    fn claim(&self, identity: &Identity, attempt: u64) -> io::Result<Option<Slot>>;
    /// Ends a claim. `keep` retains the checkpoint for a retry after an
    /// interruption; otherwise (completed or cancelled) it goes.
    fn settle(&self, slot: Slot, keep: bool);
    /// Removes unclaimed slots older than `max_age` and returns how many.
    fn sweep(&self, max_age: Duration) -> usize;
}

/// The key of a job: its canonical JSON and, per input, its size and first
/// and last 64 KiB, or its path when it cannot be read (BASE
/// `withResumableEngineScratch`).
pub fn key(job: &Value, inputs: &[PathBuf]) -> String {
    let mut hash = Sha256::new();
    hash.update(canonical(job).as_bytes());
    hash.update(b"\0");
    for input in inputs {
        // A completed scan may be reused across sessions. Never populate it from an
        // interrupted scan of a different book with the same first and last pages.
        if job["kind"] == "scan-detect"
            && let Ok(content) = crate::preview_cache::hash_file(input)
        {
            hash.update(content.as_bytes());
        } else {
            sample(&mut hash, input);
        }
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// JSON with object keys sorted at every level.
fn canonical(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(canonical).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            let fields: Vec<_> = keys
                .into_iter()
                .map(|key| format!("{}:{}", Value::from(key.as_str()), canonical(&map[key])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        scalar => scalar.to_string(),
    }
}

fn sample(hash: &mut Sha256, input: &Path) {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(input)?;
        let size = file.metadata()?.len();
        let mut bytes = format!("file:{size}:").into_bytes();
        let head = size.min(SAMPLE_BYTES);
        file.by_ref().take(head).read_to_end(&mut bytes)?;
        if size > SAMPLE_BYTES {
            let tail_start = SAMPLE_BYTES.max(size - SAMPLE_BYTES);
            file.seek(SeekFrom::Start(tail_start))?;
            file.take(size - tail_start).read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => hash.update(&bytes),
        Err(_) => {
            let path = std::path::absolute(input).unwrap_or_else(|_| input.to_owned());
            hash.update(format!("path:{}", path.display()).as_bytes());
        }
    }
    hash.update(b"\0");
}

/// The identity of an engine executable: its size and modification time.
/// A rebuilt or reinstalled engine never resumes an older engine's work.
pub fn engine_identity(engine: &Path) -> String {
    let Ok(metadata) = fs::metadata(engine) else {
        return "missing".into();
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{}:{modified}", metadata.len())
}

#[derive(Serialize, Deserialize)]
struct Record {
    identity: Identity,
    attempt: u64,
}

/// Slots as directories under `<root>/engine-checkpoints`.
pub struct DirCheckpoints {
    root: PathBuf,
    known: Mutex<Known>,
}

/// What this process knows of the slots.
#[derive(Default)]
struct Known {
    slots: HashMap<PathBuf, Seen>,
    /// Whether it has looked at all of them before.
    is_swept: bool,
}

/// A slot as this process first saw it since its last use.
struct Seen {
    /// The time its record has. Another running copy of the app can use the slot too.
    touched: Option<SystemTime>,
    since: Instant,
    /// Its age then.
    age: Duration,
}

impl Seen {
    fn now_at(dir: &Path, age: Duration, since: Instant) -> Self {
        Self {
            touched: DirCheckpoints::touched(dir),
            since,
            age,
        }
    }
}

impl DirCheckpoints {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.join(CHECKPOINTS_DIR),
            known: Mutex::default(),
        }
    }

    fn lock(dir: &Path, waiting: bool) -> io::Result<Option<File>> {
        let Some(owner) = lock_owner(dir)? else {
            return Ok(None);
        };
        Self::checked_owner(dir, waiting, owner)
    }

    fn checked_owner(dir: &Path, waiting: bool, owner: File) -> io::Result<Option<File>> {
        // The previous job can unlink an owner between our open and lock.
        // A lock on that old file gives no claim to the new directory.
        let held = witness::stat(&owner)?;
        let current = witness::path_stat(&dir.join(OWNER_FILE))?;
        if current.is_some_and(|s| (s.dev, s.ino) == (held.dev, held.ino))
            && (waiting || !Slot::waiting(dir))
        {
            return Ok(Some(owner));
        }
        // A sweep skips finished scans. Unlock even if a forked child still
        // has the file open, or the next recovery will see a busy scan.
        release(owner);
        Ok(None)
    }

    /// Discard the contents and unlink the owner while still holding it.
    /// After release a new job can own the same path. Only remove empty
    /// directories then, so its owner and files can never be deleted.
    fn discard(dir: &Path, owner: File) -> io::Result<()> {
        let result = clear(dir).and_then(|()| fs::remove_file(dir.join(OWNER_FILE)));
        release(owner);
        result?;
        fs::remove_dir(dir)
    }

    /// When a slot was last used by the clock of that moment.
    fn touched(dir: &Path) -> Option<SystemTime> {
        fs::metadata(dir.join(RECORD_FILE))
            .and_then(|metadata| metadata.modified())
            .or_else(|_| fs::metadata(dir)?.modified())
            .ok()
    }

    // Rewriting a valid receipt could truncate it on a full disk or crash.
    fn touch(dir: &Path, now: SystemTime) {
        let record = File::options().write(true).open(dir.join(RECORD_FILE));
        let _ = record.and_then(|record| record.set_modified(now));
    }

    /// How old a slot last used at `touched` is by the clock. One from the
    /// future was used before the clock was set back, so its age starts now.
    fn age(dir: &Path, touched: SystemTime, now: SystemTime) -> Duration {
        now.duration_since(touched).unwrap_or_else(|_| {
            Self::touch(dir, now);
            Duration::ZERO
        })
    }

    /// `now` is what the clock says. It can have been set forward since this
    /// process knew a slot as fresh, so a slot must also have been here for
    /// the rest of its time. Only the first sweep takes the age from the clock
    /// alone: a slot that is new or used since the last one starts at zero.
    fn sweep_at(&self, max_age: Duration, now: SystemTime) -> usize {
        self.sweep_at_with(max_age, now, Instant::now())
    }

    fn sweep_at_with(&self, max_age: Duration, now: SystemTime, monotonic: Instant) -> usize {
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        let is_first = !std::mem::replace(&mut known.is_swept, true);
        let slots = &mut known.slots;
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let dir = entry.path();
            let named = entry.file_name().to_str().is_some_and(|name| {
                name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
            });
            if !named || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(Some(owner)) = Self::lock(&dir, false) else {
                continue;
            };
            // A finished slot can outlive the cleanup worker at shutdown.
            // Only positive absence under the claim bypasses retention.
            let record = dir.join(RECORD_FILE);
            match fs::symlink_metadata(&record) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if dir.join(RETIRED).is_file() {
                        removed += usize::from(Self::discard(&dir, owner).is_ok());
                        continue;
                    }
                }
                Ok(meta) if meta.is_file() && File::open(record).is_ok() => {}
                _ => {
                    release(owner);
                    continue;
                }
            }
            let Some(touched) = Self::touched(&dir) else {
                continue;
            };
            let age = Self::age(&dir, touched, now);
            // Read again: a future timestamp may have been adjusted.
            let found = Seen::now_at(&dir, if is_first { age } else { Duration::ZERO }, monotonic);
            let slot = match slots.remove(&dir) {
                Some(slot) if slot.touched == found.touched => slot,
                _ => found,
            };
            let here = slot.age + monotonic.saturating_duration_since(slot.since);
            slots.insert(dir.clone(), slot);
            if age < max_age || here < max_age {
                release(owner);
            } else if Self::discard(&dir, owner).is_ok() {
                removed += 1;
            }
        }
        slots.retain(|dir, _| dir.is_dir());
        removed
    }
}

impl CheckpointStore for DirCheckpoints {
    fn claim(&self, identity: &Identity, attempt: u64) -> io::Result<Option<Slot>> {
        if identity.key.len() != 64 || !identity.key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("a checkpoint key is not a SHA-256"));
        }
        let dir = self.root.join(&identity.key);
        private_dir(&self.root)?;
        private_dir(&dir)?;
        let Some(owner) = Self::lock(&dir, false)? else {
            return Ok(None);
        };
        let path = dir.join(RECORD_FILE);
        let resumed = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Record>(&bytes)
                .is_ok_and(|record| record.identity == *identity),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if resumed {
            Self::touch(&dir, SystemTime::now());
        } else {
            clear(&dir)?;
            let record = Record {
                identity: identity.clone(),
                attempt,
            };
            fs::write(path, serde_json::to_vec(&record).map_err(io::Error::other)?)?;
        }
        Ok(Some(Slot {
            dir,
            resumed,
            owner: Some(owner),
        }))
    }

    fn settle(&self, mut slot: Slot, keep: bool) {
        if Slot::waiting(&slot.dir) {
            return;
        }
        if keep {
            Self::touch(&slot.dir, SystemTime::now());
            let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
            let seen = Seen::now_at(&slot.dir, Duration::ZERO, Instant::now());
            known.slots.insert(slot.dir.clone(), seen);
            return;
        }
        if let Some(owner) = slot.owner.take() {
            let _ = Self::discard(&slot.dir, owner);
        }
        let _ = fs::remove_dir(&self.root);
    }

    fn sweep(&self, max_age: Duration) -> usize {
        self.sweep_at(max_age, SystemTime::now())
    }
}

/// Claims of slots whose worker's exit was not proven. They stay held until
/// this process ends, so no retry or sweep takes a slot a worker may write.
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

impl Slot {
    pub(super) fn prune(&self, output: &Path) {
        // No surviving receipt may advertise payload we are about to delete.
        let record = self.dir.join(RECORD_FILE);
        if record.is_file()
            && fs::rename(record, self.dir.join(RETIRED))
                .and_then(|()| crate::store::fsio::sync_dir(&self.dir))
                .is_ok()
        {
            super::scratch::keep_result(&self.dir, output);
        }
    }

    /// Keeps the claim and the checkpoint until this process ends.
    pub fn hold_until_exit(mut self) {
        if let Some(owner) = self.owner.take() {
            HELD.lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(owner);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // An unsettled slot keeps its checkpoint and releases its claim.
        if let Some(owner) = self.owner.take() {
            release(owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("evb-checkpoint-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn identity(key: &str, engine: &str) -> Identity {
        Identity {
            key: key.into(),
            engine: engine.into(),
        }
    }

    #[test]
    fn failed_invalidation_keeps_output_and_all_payload() {
        let root = root("prune-failed");
        let store = DirCheckpoints::new(&root);
        let slot = store
            .claim(&identity(&"a".repeat(64), "engine"), 1)
            .unwrap()
            .unwrap();
        let record = slot.dir.join(RECORD_FILE);
        fs::remove_file(&record).unwrap();
        fs::create_dir(record).unwrap();
        let output = slot.dir.join("output");
        fs::write(&output, b"book").unwrap();
        fs::write(slot.dir.join("leaf"), b"page").unwrap();
        slot.prune(&output);
        assert_eq!(fs::read(output).unwrap(), b"book");
        assert_eq!(fs::read(slot.dir.join("leaf")).unwrap(), b"page");
        store.settle(slot, false);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    fn interrupted_result(name: &str, queued: bool) -> (PathBuf, Identity) {
        use crate::jobs::{CLEANUP, Output, Workspace};
        use std::{
            env, process,
            sync::{Arc, mpsc},
        };
        let id = identity(&"d".repeat(64), "engine");
        if let Some(root) = env::var_os("EVB_TEST_RESULT_EXIT") {
            let store = Arc::new(DirCheckpoints::new(Path::new(&root)));
            let slot = store.claim(&id, 1).unwrap().unwrap();
            let nested = slot.dir.join("job");
            fs::create_dir(&nested).unwrap();
            let path = nested.join("output");
            fs::write(&path, b"book").unwrap();
            fs::write(slot.dir.join("page-1"), b"receipt").unwrap();
            fs::write(nested.join("leaf-1-0.pdf"), b"page").unwrap();
            slot.prune(&path);
            assert!(queued);
            let (tx, _rx) = mpsc::sync_channel(0);
            CLEANUP.send(Workspace::Barrier(tx)).unwrap();
            drop(Output {
                path,
                holder: Some(Workspace::Checkpoint(store, slot)),
            });
            process::exit(74);
        }
        let root = root(name);
        let mut command = process::Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", &format!("jobs::checkpoint::tests::{name}")])
            .env("EVB_TEST_RESULT_EXIT", &root);
        if !queued {
            command.env("EVB_TEST_EXIT_ON_LEAF", "1");
        }
        let child = command.output().unwrap();
        assert_eq!(
            child.status.code(),
            Some(if queued { 74 } else { 73 }),
            "{child:?}"
        );
        (root, id)
    }

    #[test]
    #[cfg(unix)]
    fn retry_after_exit_during_pruning_starts_fresh() {
        let (root, id) = interrupted_result("retry_after_exit_during_pruning_starts_fresh", false);
        let store = DirCheckpoints::new(&root);
        let dir = store.root.join(&id.key);
        assert!(!dir.join("job/leaf-1-0.pdf").exists());
        assert!(dir.join("page-1").exists());
        let slot = store.claim(&id, 2).unwrap().unwrap();
        assert!(!slot.resumed, "resumed a receipt with no leaf");
        assert!(!slot.dir.join("page-1").exists());
        store.settle(slot, false);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn restart_after_exit_with_queued_cleanup_reclaims_result() {
        let (root, id) = interrupted_result(
            "restart_after_exit_with_queued_cleanup_reclaims_result",
            true,
        );
        let store = DirCheckpoints::new(&root);
        let dir = store.root.join(&id.key);
        assert!(dir.join("job/output").exists());
        assert!(!dir.join(RECORD_FILE).exists());
        assert_eq!(store.sweep(MAX_AGE), 1);
        assert!(!dir.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ordinary_slot_without_a_record_uses_the_directory_age() {
        let root = root("unrecorded-age");
        let store = DirCheckpoints::new(&root);
        let dir = store.root.join("a".repeat(64));
        fs::create_dir_all(&dir).unwrap();
        let owner = DirCheckpoints::lock(&dir, false).unwrap().unwrap();
        fs::write(dir.join("payload"), b"work").unwrap();
        release(owner);
        let now = fs::metadata(&dir).unwrap().modified().unwrap();
        let tick = Instant::now();
        assert_eq!(store.sweep_at_with(MAX_AGE, now, tick), 0);
        assert!(dir.join("payload").is_file());
        assert_eq!(
            store.sweep_at_with(MAX_AGE, now + MAX_AGE, tick + MAX_AGE),
            1
        );
        assert!(!dir.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sweep_spares_live_unrecorded_and_unreadable_slots() {
        let root = root("unrecorded");
        let store = DirCheckpoints::new(&root);
        let dir = store.root.join("a".repeat(64));
        fs::create_dir_all(&dir).unwrap();
        let owner = DirCheckpoints::lock(&dir, false).unwrap().unwrap();
        assert_eq!(store.sweep(Duration::ZERO), 0);
        assert!(dir.exists());
        fs::create_dir(dir.join(RECORD_FILE)).unwrap();
        fs::write(dir.join("payload"), b"data").unwrap();
        release(owner);
        assert_eq!(store.sweep(Duration::ZERO), 0);
        assert!(dir.join("payload").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_key_ignores_field_order_and_follows_the_input_bytes() {
        let root = root("key");
        fs::create_dir_all(&root).unwrap();
        let input = root.join("book.pdf");
        fs::write(&input, vec![1; 200_000]).unwrap();
        let a = key(
            &json!({"kind": "ocr", "options": {"dpi": 300, "lang": ["eng"]}}),
            std::slice::from_ref(&input),
        );
        let b = key(
            &json!({"options": {"lang": ["eng"], "dpi": 300}, "kind": "ocr"}),
            std::slice::from_ref(&input),
        );
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        let mut bytes = vec![1; 200_000];
        bytes[199_999] = 2;
        fs::write(&input, bytes).unwrap();
        assert_ne!(
            key(
                &json!({"kind": "ocr", "options": {"dpi": 300, "lang": ["eng"]}}),
                &[input]
            ),
            a
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_checkpoints_distinguish_changed_middle_pages() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = [dir.path().join("book.pdf")];
        let mut bytes = vec![0; 200_000];
        fs::write(&inputs[0], &bytes).unwrap();
        let job = json!({"kind": "scan-detect"});
        let first = key(&job, &inputs);
        bytes[100_000] = 1;
        fs::write(&inputs[0], bytes).unwrap();
        assert_ne!(first, key(&job, &inputs));
    }

    #[test]
    fn settling_a_checkpoint_never_removes_a_new_claim() {
        let root = root("race");
        let store = DirCheckpoints::new(&root);
        let id = identity(&"d".repeat(64), "engine");
        let start = std::sync::Barrier::new(2);
        for attempt in 0..512 {
            let first = store.claim(&id, attempt * 2).unwrap().unwrap();
            let next = std::thread::scope(|s| {
                s.spawn(|| {
                    start.wait();
                    store.settle(first, false);
                });
                start.wait();
                store.claim(&id, attempt * 2 + 1)
            });
            // Busy or removed during claim means the job uses fresh scratch.
            // A successful claim must still be writable and exclusive.
            if let Ok(Some(slot)) = next {
                assert!(slot.dir.join(RECORD_FILE).is_file());
                fs::write(slot.dir.join("page.json"), b"done").unwrap();
                assert!(store.claim(&id, 1024).unwrap().is_none());
                store.settle(slot, false);
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_slot_resumes_only_for_the_same_key_and_engine() {
        let root = root("resume");
        let store = DirCheckpoints::new(&root);
        let first = identity(&"a".repeat(64), "engine-1");

        let slot = store.claim(&first, 1).unwrap().unwrap();
        assert!(!slot.resumed);
        fs::write(slot.dir.join("page-1.json"), b"done").unwrap();
        // Another attempt cannot share a claimed slot.
        assert!(store.claim(&first, 2).unwrap().is_none());
        store.settle(slot, true);

        let slot = store.claim(&first, 3).unwrap().unwrap();
        assert!(slot.resumed);
        assert!(slot.dir.join("page-1.json").is_file());
        store.settle(slot, true);

        // A different engine build finds only stale scratch.
        let rebuilt = identity(&"a".repeat(64), "engine-2");
        let slot = store.claim(&rebuilt, 4).unwrap().unwrap();
        assert!(!slot.resumed);
        assert!(!slot.dir.join("page-1.json").exists());
        let dir = slot.dir.clone();
        store.settle(slot, false);
        assert!(!dir.exists());
        assert!(!root.join(CHECKPOINTS_DIR).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_resumed_checkpoint_refreshes_its_age_without_replacing_its_receipt() {
        let root = tempfile::tempdir().unwrap();
        let store = DirCheckpoints::new(root.path());
        let id = identity(&"a".repeat(64), "engine");
        let slot = store.claim(&id, 1).unwrap().unwrap();
        let record = slot.dir.join(RECORD_FILE);
        let page = slot.dir.join("page-400.json");
        fs::write(&page, b"finished").unwrap();
        let receipt = fs::read(&record).unwrap();
        let age = || {
            File::options()
                .write(true)
                .open(&record)
                .unwrap()
                .set_modified(SystemTime::now() - 2 * MAX_AGE)
                .unwrap();
        };
        age();
        drop(slot); // The process exited without settling.
        let resumed = store.claim(&id, 2).unwrap().unwrap();
        assert!(resumed.resumed);
        assert_eq!(fs::read(&record).unwrap(), receipt);
        assert!(fs::metadata(&record).unwrap().modified().unwrap() > SystemTime::now() - MAX_AGE);
        age();
        store.settle(resumed, true);
        assert_eq!(DirCheckpoints::new(root.path()).sweep(MAX_AGE), 0);
        assert_eq!(fs::read(&record).unwrap(), receipt);

        // A read error is not evidence that this slot is stale.
        fs::remove_file(&record).unwrap();
        fs::create_dir(&record).unwrap();
        assert!(store.claim(&id, 3).is_err());
        assert_eq!(fs::read(page).unwrap(), b"finished");
    }

    #[test]
    fn sweep_removes_old_unclaimed_slots() {
        let root = root("sweep");
        let store = DirCheckpoints::new(&root);
        let held = store
            .claim(&identity(&"b".repeat(64), "e"), 1)
            .unwrap()
            .unwrap();
        let kept = store
            .claim(&identity(&"c".repeat(64), "e"), 2)
            .unwrap()
            .unwrap();
        let kept_dir = kept.dir.clone();
        store.settle(kept, true);
        assert_eq!(store.sweep(MAX_AGE), 0);
        assert_eq!(store.sweep(Duration::ZERO), 1);
        assert!(!kept_dir.exists());
        assert!(held.dir.is_dir());
        store.settle(held, false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_clock_set_forward_or_back_does_not_age_a_fresh_checkpoint() {
        let root = root("clock");
        let store = DirCheckpoints::new(&root);
        let slot = store.claim(&identity(&"d".repeat(64), "e"), 1).unwrap();
        let dir = slot.as_ref().unwrap().dir.clone();
        store.settle(slot.unwrap(), true);
        let now = SystemTime::now();
        assert_eq!(store.sweep_at(MAX_AGE, now + 2 * MAX_AGE), 0);

        // One an earlier session left, seen while the clock was right.
        let next = DirCheckpoints::new(&root);
        assert_eq!(next.sweep_at(MAX_AGE, now), 0);
        assert_eq!(next.sweep_at(MAX_AGE, now + 2 * MAX_AGE), 0);

        // Set back: used in what is now the future. It starts to age again.
        let before = now - 2 * MAX_AGE;
        assert_eq!(DirCheckpoints::new(&root).sweep_at(MAX_AGE, before), 0);
        let touched = fs::metadata(dir.join(RECORD_FILE)).unwrap().modified();
        assert!(touched.unwrap() < now - MAX_AGE);

        // A day old by the clock for a session that never saw it fresh.
        assert_eq!(DirCheckpoints::new(&root).sweep_at(MAX_AGE, now), 1);
        assert!(!dir.exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// Two copies of the app share the slots, and the clock is set forward while both run.
    #[test]
    fn what_another_copy_of_the_app_used_since_starts_to_age_again() {
        let root = root("shared");
        let (open, other) = (DirCheckpoints::new(&root), DirCheckpoints::new(&root));
        let use_slot = |key: &str| {
            let slot = other.claim(&identity(&key.repeat(64), "e"), 1).unwrap();
            let slot = slot.unwrap();
            let dir = slot.dir.clone();
            other.settle(slot, true);
            dir
        };
        let [renewed, left] = ["1", "2"].map(use_slot);
        // Both have a minute left of their day when the open copy first looks.
        let now = SystemTime::now();
        let mono = Instant::now();
        let moment = Duration::from_secs(60);
        for dir in [&renewed, &left] {
            let record = File::options().write(true).open(dir.join(RECORD_FILE));
            let used = now - MAX_AGE + moment;
            record.unwrap().set_modified(used).unwrap();
        }
        assert_eq!(open.sweep_at_with(MAX_AGE, now, mono), 0);
        assert_eq!(use_slot("1"), renewed);
        let new = use_slot("3");
        assert_eq!(
            open.sweep_at_with(MAX_AGE, now + 2 * MAX_AGE, mono + moment),
            1
        );
        assert!(renewed.is_dir() && new.is_dir() && !left.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
