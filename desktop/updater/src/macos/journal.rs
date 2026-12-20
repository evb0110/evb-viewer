//! The transaction journal in the staging directory. Each phase is written
//! durably before the step it announces, and recovery decides from what is
//! actually on disk (which bundle version sits at the target), so the journal
//! only needs to say how far the helper meant to get.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::swap::write_durable;
use super::{Error, JOURNAL_FILE, Reason};

const SCHEMA: u32 = 1;
/// Never place the rollback copy in the selector's disposable scratch tree.
pub(super) const SWAP_APP: &str = "swap.app";
const MAX_JOURNAL_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// The helper holds the lock and verified the staged copy. Nothing moved.
    Verified,
    /// The app committed its quit after preservation.
    Committed,
    /// About to exchange the staged copy and the installed bundle.
    Swapping,
    /// The new version is installed; the previous one is the staged copy.
    Swapped,
    /// The new version was launched and has not acknowledged yet.
    Launched,
    Installed,
    RolledBack,
    NotApplied,
}

impl Phase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Installed | Self::RolledBack | Self::NotApplied)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub schema: u32,
    pub target: PathBuf,
    /// The verified copy before the exchange, the previous bundle after it.
    pub staged: PathBuf,
    pub old_version: String,
    pub new_version: String,
    pub phase: Phase,
    pub reason: Option<Reason>,
    pub detail: Option<String>,
}

impl Journal {
    pub(crate) fn new(
        target: PathBuf,
        staged: PathBuf,
        old_version: String,
        new_version: String,
    ) -> Self {
        Self {
            schema: SCHEMA,
            target,
            staged,
            old_version,
            new_version,
            phase: Phase::Verified,
            reason: None,
            detail: None,
        }
    }

    pub fn load(dir: &Path) -> Result<Option<Self>, Error> {
        let path = dir.join(JOURNAL_FILE);
        let bytes = match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || metadata.len() > MAX_JOURNAL_BYTES => {
                return Err(Error::new(
                    Reason::Invalid,
                    "journal is not a small regular file",
                ));
            }
            Ok(_) => fs::read(&path).map_err(|error| Error::io("reading the journal", error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io("reading the journal", error)),
        };
        let journal: Self = serde_json::from_slice(&bytes)
            .map_err(|error| Error::new(Reason::Invalid, format!("journal: {error}")))?;
        let dir = dir
            .canonicalize()
            .map_err(|error| Error::io("resolving the staging directory", error))?;
        if journal.schema != SCHEMA
            || !journal.target.is_absolute()
            || journal.target.starts_with(&dir)
            || journal.staged != dir.join(SWAP_APP)
            || journal
                .target
                .extension()
                .is_none_or(|extension| extension != "app")
        {
            return Err(Error::new(
                Reason::Invalid,
                "journal schema or paths are invalid",
            ));
        }
        Ok(Some(journal))
    }

    pub(crate) fn store(&self, dir: &Path) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| Error::new(Reason::Io, error.to_string()))?;
        write_durable(&dir.join(JOURNAL_FILE), &bytes)
            .map_err(|error| Error::io("writing the journal", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_round_trips_and_rejects_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Journal::load(dir.path()).unwrap(), None);
        let mut journal = Journal::new(
            "/Applications/A.app".into(),
            dir.path().canonicalize().unwrap().join(SWAP_APP),
            "0.1.1".into(),
            "0.1.2".into(),
        );
        journal.phase = Phase::Swapped;
        journal.store(dir.path()).unwrap();
        assert_eq!(Journal::load(dir.path()).unwrap(), Some(journal));
        let text = fs::read_to_string(dir.path().join(JOURNAL_FILE))
            .unwrap()
            .replacen('{', "{\"trust\":\"none\",", 1);
        fs::write(dir.path().join(JOURNAL_FILE), text).unwrap();
        assert_eq!(
            Journal::load(dir.path()).unwrap_err().reason,
            Reason::Invalid
        );
    }
}
