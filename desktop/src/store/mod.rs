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

pub mod directory;
pub mod drill;
pub mod fsio;
pub mod guard;
pub mod lease;
pub mod manifest;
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
    /// The directory lost track of its manifest and refuses every call until it is opened again.
    Refused(String),
    /// Save As would replace a protected signed original.
    SignedOriginal,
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
            Self::Invalid(reason) | Self::Damaged(reason) | Self::Refused(reason) => {
                f.write_str(reason)
            }
            Self::SignedOriginal => f.write_str(
                "Cannot overwrite the signed original PDF; choose a different file location.",
            ),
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
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Opens `root` for reading and writing, refusing a live profile of an installed EVB Viewer.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        if let Some(live) = guard::live_root_of(root, &guard::Environment::current()) {
            return Err(StoreError::LiveProfile(live));
        }
        let root = std::path::absolute(root)?;
        Ok(Self { root })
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

/// The native profile's `document-store` folder. `EVB_NEXT_STORE_DIR`, when absolute, replaces it for tests
/// and rehearsals.
pub fn native_root() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("EVB_NEXT_STORE_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
    {
        return Ok(dir);
    }
    Ok(profile_root()?.join("document-store"))
}

/// Stands in for M11's `application::profile_root()` (the platform configuration folder and the product
/// name) until the bootstrap lands; replace it then.
fn profile_root() -> io::Result<PathBuf> {
    const PRODUCT_NAME: &str = "EVB Viewer Next";
    let var = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    };
    let config = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|home| home.join(".config")))
    };
    config
        .map(|config| config.join(PRODUCT_NAME))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no configuration folder"))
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
}
