//! The document store of D14 (M12, owner O4): a Rust implementation of `packages/document-store` and the
//! desktop publication of `electron/file-access`, reading and writing the same files, so the old app opens
//! what this one writes and the other way round.
//!
//! - `witness`: content witnesses and the metadata facts both apps compare.
//! - `manifest`: manifest version 1, decoded exactly as `manifest.ts` accepts it.
//! - `directory`: one document directory, its recovery and its Save transaction (section 10.2, S0 to S6).
//! - `publication` and `replace`: publication to a user's file, kept originals, the replacement journal.
//! - `lease`: destination locks and read leases on revision files.
//! - `signed`: protected signed originals.
//! - `guard`: no write to a live profile.

mod access;
mod attributes;
pub mod directory;
pub mod drill;
pub mod fsio;
pub mod guard;
pub(crate) mod installed;
#[cfg(test)]
pub use installed::space::ROOM;
pub use installed::space::leaves_room;
pub mod kept_notices;
pub mod lease;
pub mod manifest;
pub mod meanwhile;
pub mod publication;
pub mod replace;
pub mod signed;
pub mod witness;

#[cfg(test)]
mod tests;

use manifest::PendingPublish;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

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

    /// Whether this refusal is a store storage failure (full disk, I/O error, or uncertain
    /// manifest) where a finished validated PDF should stay with its feature owner for retry.
    pub fn is_storage_refusal(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Uncertain(_))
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
    refused: std::sync::Arc<std::collections::BTreeSet<String>>,
    // A background checkpoint or Save can outlive the last window.
    owner: Option<std::sync::Arc<Ownership>>,
}

struct Ownership {
    // Released before the profile, so the next start finds both free.
    _store: Option<installed::lock::StoreLock>,
    _instance: crate::application::Instance,
    activation: Option<installed::Activation>,
    unrecorded: installed::left_out::Untold,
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

    fn diagnostic(named: Option<PathBuf>) -> io::Result<Self> {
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
    ) -> io::Result<Option<Self>> {
        let named = || {
            (!crate::version::is_packaged())
                .then(|| std::env::var_os("EVB_NEXT_STORE_DIR"))
                .flatten()
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
        };
        let Some(owner) = owner else {
            return Self::diagnostic(named()).map(Some);
        };
        let (mut store, activation, lock, unrecorded) =
            if let Some((profile, chosen)) = owner.installed_profile().zip(chosen) {
                let prepared = installed::prepare(profile, chosen)?;
                let store = Self {
                    root: prepared.root,
                    refused: prepared.refused.into(),
                    owner: None,
                };
                (
                    store,
                    prepared.activation,
                    prepared.lock,
                    prepared.unrecorded,
                )
            } else if crate::version::product_name() == crate::version::NEXT_NAME {
                let root = match named() {
                    Some(root) => root,
                    None => crate::application::profile_root()?.join("document-store"),
                };
                let store = Self::open(&root).map_err(io::Error::other)?;
                (store, None, None, Default::default())
            } else {
                return Ok(None);
            };
        store.owner = Some(std::sync::Arc::new(Ownership {
            _store: lock,
            _instance: owner,
            activation,
            unrecorded,
        }));
        Ok(Some(store))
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

    /// Runs `/usr/bin/hdiutil`, retrying a few times only when it exits with code 16
    /// (macOS DiskImages `EBUSY` on a busy host). Any other failure returns an
    /// error at once with stdout and stderr. When `cleanup_image` is set, a
    /// half-made image is removed before the next attempt.
    #[cfg(target_os = "macos")]
    fn run_hdiutil(
        arguments: &[&std::ffi::OsStr],
        cleanup_image: Option<&std::path::Path>,
    ) -> Result<(), String> {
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
                return Ok(());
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
        mountpoint: PathBuf,
        detached: bool,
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
            if let Err(err) = run_hdiutil(&attach, None) {
                let _ = std::fs::remove_file(image);
                panic!("{err}");
            }
            Self {
                mountpoint: mountpoint.to_path_buf(),
                detached: false,
            }
        }

        /// Detaches the mounted image, retrying only on transient exit code 16 (`EBUSY`).
        pub fn detach(mut self) {
            self.detached = true;
            let detach = [
                std::ffi::OsStr::new("detach"),
                std::ffi::OsStr::new("-force"),
                self.mountpoint.as_os_str(),
            ];
            if let Err(err) = run_hdiutil(&detach, None) {
                panic!("{err}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for MountedDiskImage {
        fn drop(&mut self) {
            if self.detached {
                return;
            }
            let detach = [
                std::ffi::OsStr::new("detach"),
                std::ffi::OsStr::new("-force"),
                self.mountpoint.as_os_str(),
            ];
            if let Err(err) = run_hdiutil(&detach, None) {
                if !std::thread::panicking() {
                    panic!("{err}");
                }
                eprintln!("{err}");
            }
        }
    }
}
