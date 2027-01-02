//! The document store of D14 (M12, owner O4): a Rust implementation of `packages/document-store` and the
//! desktop publication of `electron/file-access`, reading and writing the same files, so the old app opens
//! what this one writes and the other way round.
//!
//! - `witness`: content witnesses and the metadata facts both apps compare.
//! - `manifest`: manifest version 1, decoded exactly as `manifest.ts` accepts it.
//! - `directory`: one document directory, its recovery and its Save transaction (section 10.2, S0 to S6).
//! - `publication` and `replace`: publication to a user's file, kept originals, the replacement journal.
//! - `lease`: destination locks and read leases on revision files.
//! - `name_locks` and `place`: the same locks for every other process, and which one stands for a file.
//! - `reach`: whether the drives of the user's files answer, asked before a start reads them.
//! - `signed`: protected signed originals.
//! - `guard`: no write to a live profile.
//! - `gate`: the end of this process's right to write into its store.
//! - `held`: the user's files that stay open with their document.

mod access;
pub(crate) mod attributes;
pub mod directory;
pub mod drill;
pub mod fsio;
pub(crate) mod gate;
pub mod guard;
pub(crate) mod held;
pub(crate) mod installed;
#[cfg(test)]
pub use installed::space::ROOM;
pub use installed::space::{CopySpace, leaves_room};
pub mod kept_notices;
pub mod lease;
pub mod manifest;
pub mod meanwhile;
pub(crate) mod name_locks;
mod place;
pub mod publication;
pub(crate) mod reach;
pub mod replace;
pub mod signed;
pub mod witness;

#[cfg(test)]
mod tests;

use manifest::PendingPublish;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    /// Input the store refuses: a bad id, an unreadable manifest, a change the revision cannot take.
    Invalid(String),
    /// The unsaved work is in a revision file that is missing or cut short (`DamagedDocumentError`).
    Damaged(String),
    /// The start's inspection refused the working copy, and it stays as it is.
    Refused(String),
    /// A commit failed and the disk shows neither manifest, so the change may have landed. The directory
    /// refuses every call until it is opened again.
    Uncertain(String),
    /// Save As would replace a protected signed original.
    SignedOriginal,
    /// Save As would replace a damaged original that may hold pages the working copy lacks.
    IncompleteOriginal,
    /// Save As to a name where a file stands that must not be replaced.
    NameTaken,
    /// Save As to a path the store reserves or cannot publish to.
    ReservedTarget(String),
    /// The store root lies in a live profile of an installed EVB Viewer.
    LiveProfile(PathBuf),
    /// A publication failed (`SavePublicationError`). `external_write_committed`: `Some(false)` before the
    /// bytes were staged, `None` when the outcome is unknown, `Some(true)` when only acknowledgement failed.
    Publication(Box<PublicationFailure>),
}

#[derive(Debug)]
pub struct PublicationFailure {
    pub cause: StoreError,
    pub external_write_committed: Option<bool>,
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub pending_publish: Option<PendingPublish>,
}

impl StoreError {
    pub fn publication(
        cause: StoreError,
        external_write_committed: Option<bool>,
        pending_publish: Option<PendingPublish>,
    ) -> Self {
        Self::Publication(Box::new(PublicationFailure {
            cause,
            external_write_committed,
            pending_publish,
        }))
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Invalid(reason)
            | Self::Damaged(reason)
            | Self::Refused(reason)
            | Self::Uncertain(reason) => f.write_str(reason),
            Self::SignedOriginal => f.write_str(
                "Cannot overwrite the signed original PDF; choose a different file location.",
            ),
            Self::IncompleteOriginal => f.write_str(
                "Cannot overwrite the damaged original PDF, which may hold more pages; choose a different file location.",
            ),
            Self::NameTaken => f.write_str("A file with this name is already there."),
            Self::ReservedTarget(reason) => write!(f, "Invalid file path: {reason}"),
            Self::LiveProfile(root) => write!(
                f,
                "refusing to write inside the live EVB Viewer profile at {}",
                root.display()
            ),
            Self::Publication(failure) => write!(f, "{}", failure.cause),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

/// A store root: `documents/<id>/` directories and `signed-originals/<id>.json` records, the layout the
/// old app keeps under its profile namespace's `document-store` folder.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    /// Documents the start's inspection found damaged or unfamiliar. Opening one could change its files.
    refused: Arc<std::collections::BTreeSet<String>>,
    // A background checkpoint or Save can outlive the last window.
    owner: Option<Arc<Ownership>>,
}

/// First window placement and the rest of the inspection, which may ask a silent drive.
pub(crate) type Start<T> = (
    Option<crate::shell::placement::Placement>,
    Box<dyn FnOnce() -> T + Send>,
);

struct Ownership {
    // Released before the profile, so the next start finds both free.
    store: Option<installed::lock::StoreLock>,
    instance: crate::application::Instance,
    activation: Option<installed::Activation>,
    unrecorded: installed::left_out::Untold,
}

static OWNED: Mutex<Weak<Ownership>> = Mutex::new(Weak::new());

/// Gives the store and the profile back as the last step of every exit. Work that hangs in a dead drive
/// keeps its share of the ownership, and on Unix the process with all its files, until the drive answers;
/// the next start must not wait for that. No thread writes into the store any more by then (`gate`). A write
/// that does not end in time keeps everything: the system gives it back when the process is gone. A Save that
/// still waits for its drive keeps the locks of its names (`name_locks`).
/// Waits at most two seconds for this computer's own disk.
pub(crate) fn release_owned() {
    let owned = OWNED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(owned) = owned.upgrade() else {
        return;
    };
    gate::close();
    if !gate::has_drained(std::time::Duration::from_secs(1)) {
        return;
    }
    let (done, released) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("evb-release".into())
        .spawn(move || {
            if let Some(store) = &owned.store {
                store.release();
            }
            owned.instance.release();
            let _ = done.send(());
        });
    let _ = released.recv_timeout(std::time::Duration::from_secs(1));
}

/// AppKit ends the process inside its run loop, and other exits have their own ways: this is after all.
#[cfg(unix)]
extern "C" fn release_at_exit() {
    release_owned();
}

impl Ownership {
    fn until_exit(self) -> Arc<Self> {
        let owned = Arc::new(self);
        *OWNED.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&owned);
        #[cfg(unix)]
        // SAFETY: the function takes nothing, does not unwind and ends within two seconds.
        unsafe {
            libc::atexit(release_at_exit);
        }
        owned
    }
}

impl Store {
    /// Opens `root` for reading and writing, refusing a live profile of an installed EVB Viewer.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        if let Some(live) = guard::live_root_of(root, &guard::Environment::current()) {
            return Err(StoreError::LiveProfile(live));
        }
        let root = std::path::absolute(root)?;
        Ok(Self {
            root,
            refused: Default::default(),
            owner: None,
        })
    }

    /// Before the first step on a file of the user, in every app of this user and in the takeover between them:
    /// they meet only in one folder. On Windows that is the local application data, which does not roam.
    pub(crate) fn begin_name_locks() -> io::Result<()> {
        let state = guard::installed_state(&guard::Environment::current())
            .ok_or_else(|| fsio::invalid("no local application state folder"))?;
        name_locks::begin(&state);
        Ok(())
    }

    fn diagnostic(named: Option<PathBuf>) -> io::Result<Self> {
        // Its store is its own, but the files it opens are those of the user.
        Self::begin_name_locks()?;
        if let Some(root) = named {
            return Self::open(&root).map_err(io::Error::other);
        }
        // This process made the folder. `open` refuses it, because earlier releases kept live state
        // in temporary folders with such names.
        Ok(Self {
            root: crate::application::state_root(None)?.join("document-store"),
            refused: Default::default(),
            owner: None,
        })
    }

    /// Only the application instance owns a live profile. Diagnostics have no instance. They get
    /// the folder that `EVB_NEXT_STORE_DIR` names in a development build, or one of their own.
    /// `chosen` is the store of the owner's installed profile.
    pub fn for_session(
        owner: Option<crate::application::Instance>,
        chosen: Option<installed::Chosen>,
    ) -> io::Result<Start<Option<Self>>> {
        let named = || {
            (!crate::version::is_packaged())
                .then(|| std::env::var_os("EVB_NEXT_STORE_DIR"))
                .flatten()
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
        };
        let Some(owner) = owner else {
            let store = Self::diagnostic(named())?;
            return Ok((None, Box::new(move || Some(store))));
        };
        let (placement, finish) =
            if let Some((profile, chosen)) = owner.installed_profile().zip(chosen) {
                installed::prepare(profile, chosen)?
            } else if crate::version::product_name() == crate::version::NEXT_NAME {
                let root = match named() {
                    Some(root) => root,
                    None => crate::application::profile_root()?.join("document-store"),
                };
                let mut store = Self::open(&root).map_err(io::Error::other)?;
                Self::begin_name_locks()?;
                store.owner = Some(
                    Ownership {
                        store: None,
                        instance: owner,
                        activation: None,
                        unrecorded: Default::default(),
                    }
                    .until_exit(),
                );
                return Ok((None, Box::new(move || Some(store))));
            } else {
                return Ok((None, Box::new(|| None)));
            };
        Ok((
            placement,
            Box::new(move || {
                let prepared = finish();
                let owned = Ownership {
                    store: prepared.lock,
                    instance: owner,
                    activation: prepared.activation,
                    unrecorded: prepared.unrecorded,
                };
                Some(Self {
                    root: prepared.root,
                    refused: prepared.refused.into(),
                    owner: Some(owned.until_exit()),
                })
            }),
        ))
    }

    /// What this start left out and could not record on disk.
    pub(crate) fn unrecorded(&self) -> installed::left_out::Untold {
        self.owner
            .as_ref()
            .map(|owner| owner.unrecorded.clone())
            .unwrap_or_default()
    }

    pub fn needs_activation_inspection(&self) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.activation.is_some())
    }

    /// Whether this store holds the installed profile's store lock.
    pub fn has_lock(&self) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.store.is_some())
    }

    /// Keep the claim alive until the receipt has reached disk, even if
    /// the final window closes while the background job is running.
    pub fn activation_write(
        &self,
        documents: usize,
    ) -> Option<impl FnOnce() -> io::Result<()> + Send + 'static> {
        let owner = self.owner.clone()?;
        owner.activation.as_ref()?;
        Some(move || owner.activation.as_ref().unwrap().ready(documents))
    }

    /// Whether this session leaves the document alone. Even its file must not be touched.
    pub(crate) fn leaves_alone(&self, id: &str) -> bool {
        self.refused.contains(id)
            || self
                .files_of(id)
                .iter()
                .any(|file| reach::is_known_silent(file))
    }

    /// Whether this start does not open the document at all.
    pub(crate) fn stays_closed(&self, id: &str) -> bool {
        self.refused.contains(id) || self.waits_for_drive(id)
    }

    /// Whether the document cannot be shown before the drive of its file answers. One whose bytes are all
    /// here opens without it.
    pub(crate) fn waits_for_drive(&self, id: &str) -> bool {
        installed::waits_for_drive(&self.directory(id))
    }

    fn directory(&self, id: &str) -> PathBuf {
        self.root.join(manifest::DOCUMENTS_DIR).join(id)
    }

    /// The user's files that the document belongs to.
    pub(crate) fn files_of(&self, id: &str) -> Vec<PathBuf> {
        installed::files_of(&self.directory(id))
    }

    /// What `work` finds with the document `id`, which goes on without the drives of its files that do not
    /// answer. The store that `work` gets does not keep the profile, so the next start need not wait for
    /// a thread that stayed behind.
    pub(crate) fn on_drive<T: Send + 'static>(
        &self,
        id: &str,
        work: impl Fn(&Self) -> T + Clone + Send + 'static,
    ) -> T {
        let store = Self {
            owner: None,
            ..self.clone()
        };
        reach::without_silent(&self.files_of(id), move || work(&store))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The ids of the document directories under `documents/`.
    #[allow(
        dead_code,
        reason = "store API for the callers after M13 (claims, page operations, in-place OCR)"
    )]
    pub fn document_ids(&self) -> io::Result<Vec<String>> {
        let mut ids: Vec<_> = fsio::list(&self.root.join(manifest::DOCUMENTS_DIR))?
            .into_iter()
            .filter(|id| manifest::is_store_id(id))
            .collect();
        ids.sort();
        Ok(ids)
    }
}

#[cfg(test)]
pub mod testing {
    use std::path::PathBuf;

    /// A fresh scratch folder under the session's temp folder, never inside a profile.
    pub fn scratch(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("evb-store-{label}-{}", super::fsio::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Like a file manager recording last use, change only ctime, even on a coarse clock.
    #[cfg(target_os = "linux")]
    pub fn mark_used(path: &std::path::Path) {
        let file = std::fs::File::open(path).unwrap();
        let before = super::witness::stat(&file).unwrap();
        let start = std::time::Instant::now();
        while super::witness::stat(&file).unwrap().ctime_ns == before.ctime_ns {
            assert!(start.elapsed() < std::time::Duration::from_secs(2));
            // ext4 skips a write of the value the attribute already has.
            let now = start.elapsed().as_nanos().to_ne_bytes();
            super::attributes::sys::set(&file, c"user.lastuseddate", &now).unwrap();
        }
    }

    /// The child processes started from now on keep `file` open.
    #[cfg(unix)]
    pub fn share_with_children(file: &std::fs::File) {
        use std::os::fd::AsRawFd as _;
        // SAFETY: the descriptor is open.
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
    }

    /// Runs `/usr/bin/hdiutil`, retrying a few times only when it exits with code 16
    /// (macOS DiskImages `EBUSY` on a busy host). Any other failure returns an
    /// error at once with stdout and stderr. When `cleanup_image` is set, a
    /// half-made image is removed before the next attempt.
    #[cfg(target_os = "macos")]
    fn run_hdiutil(
        arguments: &[&std::ffi::OsStr],
        cleanup_image: Option<&std::path::Path>,
    ) -> Result<String, String> {
        const PROGRAM: &str = "/usr/bin/hdiutil";
        const EBUSY_EXIT_CODE: i32 = 16;
        const MAX_ATTEMPTS: usize = 8;
        let mut last = None;
        for attempt in 0..MAX_ATTEMPTS {
            let done = std::process::Command::new(PROGRAM)
                .args(arguments)
                .output()
                .map_err(|err| format!("{PROGRAM} {arguments:?} failed to spawn: {err}"))?;
            if done.status.success() {
                return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
            }
            let busy = done.status.code() == Some(EBUSY_EXIT_CODE);
            last = Some(done);
            if !busy || attempt + 1 == MAX_ATTEMPTS {
                break;
            }
            if let Some(image) = cleanup_image {
                let _ = std::fs::remove_file(image);
            }
            let pause_ms = 250 * (attempt as u64 + 1).min(4);
            // chance-ok: macOS DiskImages returns exit 16 (EBUSY) transiently with no readiness event.
            std::thread::sleep(std::time::Duration::from_millis(pause_ms));
        }
        let done = last.unwrap();
        Err(format!(
            "{PROGRAM} {arguments:?} failed (status {:?}):\nstdout: {}\nstderr: {}",
            done.status.code(),
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr),
        ))
    }

    /// A macOS disk image created and attached for a test, guaranteed to detach on drop.
    #[cfg(target_os = "macos")]
    pub struct MountedDiskImage {
        /// The whole disk. Unlike the mount point it stays after a detach that
        /// unmounts the volume and then finds the disk busy, so a retry finds it.
        device: String,
    }

    #[cfg(target_os = "macos")]
    impl MountedDiskImage {
        /// Creates a 40 MiB image with filesystem `fs` and attaches it at `mountpoint`,
        /// retrying `hdiutil` only on transient exit code 16 (`EBUSY`).
        pub fn create_and_attach(
            image: &std::path::Path,
            mountpoint: &std::path::Path,
            fs: &str,
        ) -> Self {
            use std::ffi::OsStr;
            let create = [
                OsStr::new("create"),
                OsStr::new("-size"),
                OsStr::new("40m"),
                OsStr::new("-fs"),
                OsStr::new(fs),
                OsStr::new("-volname"),
                OsStr::new("EVBTEST"),
                image.as_os_str(),
            ];
            if let Err(err) = run_hdiutil(&create, Some(image)) {
                panic!("{err}");
            }
            let attach = [
                OsStr::new("attach"),
                OsStr::new("-nobrowse"),
                OsStr::new("-mountpoint"),
                mountpoint.as_os_str(),
                image.as_os_str(),
            ];
            match run_hdiutil(&attach, None) {
                // The first line of the answer starts with the whole disk.
                Ok(said) => Self {
                    device: said.split_whitespace().next().unwrap().to_owned(),
                },
                Err(err) => {
                    let _ = std::fs::remove_file(image);
                    panic!("{err}");
                }
            }
        }

        /// Detaches the mounted image, retrying only on transient exit code 16 (`EBUSY`).
        pub fn detach(self) {}
    }

    #[cfg(target_os = "macos")]
    impl Drop for MountedDiskImage {
        fn drop(&mut self) {
            let detach = ["detach", "-force", &self.device].map(std::ffi::OsStr::new);
            if let Err(err) = run_hdiutil(&detach, None) {
                if !std::thread::panicking() {
                    panic!("{err}");
                }
                eprintln!("{err}");
            }
        }
    }
}
