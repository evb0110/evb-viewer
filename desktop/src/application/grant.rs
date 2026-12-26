//! A read grant names one regular local file selected by the user. Hold the
//! handle for this document's lifetime. Recheck both the name and the handle
//! before crossing into another engine job, even when size and mtime match.
use crate::{
    bounded_json::{is_place, shown},
    engine::Error,
    store::{fsio, witness},
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct Grant {
    pub path: PathBuf,
    handle: Arc<File>,
    source: witness::Stat,
    seen: Version,
    /// The names that lead to this file, as found when it was granted: `path`, that as the store spells a
    /// destination, and that with every link followed.
    names: Arc<[PathBuf; 3]>,
    /// Whether the volume gave the unchanged file another id when it was asked again.
    is_renumbered: bool,
}

/// A file as one look found it.
#[derive(Clone, Debug)]
pub(crate) struct Version {
    /// Its `witness::approval`, or a witness that names no last change.
    pub witness: String,
    /// Whether every later change shows in that version (`witness::Seen::lasting`).
    pub lasts: bool,
}

impl Version {
    pub fn of(file: &File, stat: &witness::Stat) -> Self {
        let lasting = witness::Seen::at(file, stat).lasting();
        Self {
            lasts: lasting.is_some(),
            witness: lasting.unwrap_or_else(|| witness::approval_of(file, stat)),
        }
    }
}

/// What a chosen file is to one that was seen before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Standing {
    /// Another file, or changed since.
    Other,
    /// The same by all that can be seen, but a change could have left no trace.
    Unproven,
    /// The same file, unchanged since.
    Same,
}

impl Grant {
    pub fn acquire(path: PathBuf) -> Result<Self, Error> {
        if path.to_str().is_none() {
            return Err(Error::new(
                "invalid-source",
                "The file path is not valid UTF-8",
            ));
        }
        if path.to_str().is_some_and(|path| !is_place(path)) {
            let shown = shown(&path.to_string_lossy()).into_owned();
            return Err(Error::new(
                "not-found",
                format!("The place of this file is unknown: {shown}"),
            ));
        }
        if !fs::metadata(&path).map_err(acquire_error)?.is_file() {
            return Err(Error::new("invalid-source", "Choose a document file"));
        }
        let handle = Arc::new(File::open(&path).map_err(acquire_error)?);
        let source = witness::stat(&handle)?;
        let seen = Version::of(&handle, &source);
        let spelled = fsio::resolve_destination(&path)?;
        let real = fs::canonicalize(&path).unwrap_or_else(|_| spelled.clone());
        let again = witness::path_fact(&path).ok().flatten();
        let is_renumbered = witness::renumbered(again.as_deref(), Some(&source.fact()));
        Ok(Self {
            names: Arc::new([path.clone(), spelled, real]),
            path,
            handle,
            source,
            seen,
            is_renumbered,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.source.size == 0
    }

    pub(crate) fn fact(&self) -> String {
        self.source.fact()
    }

    pub(crate) fn version(&self) -> &str {
        &self.seen.witness
    }

    /// Whether every later change of the file shows in its `version`.
    pub(crate) fn lasts(&self) -> bool {
        self.seen.lasts
    }

    /// What this file is to the one of `other`, granted before.
    pub(crate) fn standing(&self, other: &Grant) -> Standing {
        if Arc::ptr_eq(&self.handle, &other.handle) {
            return Standing::Same;
        }
        self.compare(&*other.names, &other.seen)
    }

    /// What this file is to the one that was `seen` at `path`, whatever its name is now.
    pub(crate) fn version_of(&self, path: &Path, seen: &Version) -> Standing {
        self.compare(&[path.to_owned()], seen)
    }

    /// The window thread asks this for every open document, so no file is touched: the drive of any of them
    /// can stop answering. Names that were not found to lead to one file prove nothing.
    fn compare(&self, names: &[PathBuf], seen: &Version) -> Standing {
        let fact = self.source.fact();
        let known = witness::approved_fact(&seen.witness).unwrap_or(&seen.witness);
        if self.source.ino != 0 && witness::same(Some(&fact), Some(known)) {
            // A program can write other bytes and put the size and the time back.
            return if seen.lasts && witness::proves_unchanged(self.version(), &seen.witness) {
                Standing::Same
            } else {
                Standing::Unproven
            };
        }
        let is_like = witness::same_version(Some(&fact), Some(known))
            && names.iter().any(|name| self.names.contains(name))
            && (self.source.ino == 0 || witness::file_id(known).is_none() || self.is_renumbered);
        if is_like {
            Standing::Unproven
        } else {
            Standing::Other
        }
    }

    /// Whether an unread document at `path` is of this file, by its name alone. Touches no file.
    pub fn names(&self, path: &Path) -> bool {
        self.names.iter().any(|name| name == path)
    }

    pub fn recheck(&self) -> Result<(), Error> {
        if witness::stat(&self.handle)?.fact() != self.source.fact()
            || witness::path_fact(&self.path)?.as_deref() != Some(&self.source.fact())
        {
            return Err(Error::new(
                "revision",
                "The document was replaced or modified. Reopen it before continuing.",
            ));
        }
        Ok(())
    }
}

// Classify only failures to acquire the selected file. A missing helper
// or an unreadable scratch directory must not blame that file.
fn acquire_error(error: io::Error) -> Error {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "not-found",
        io::ErrorKind::PermissionDenied => "permission-denied",
        _ => return error.into(),
    };
    Error::new(code, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_selected_file_is_distinct_from_other_io_failures() {
        let dir = tempfile::tempdir().unwrap();
        let error = Grant::acquire(dir.path().join("missing.pdf"))
            .err()
            .unwrap();
        assert_eq!(error.code, "not-found");
        assert_eq!(
            acquire_error(io::ErrorKind::PermissionDenied.into()).code,
            "permission-denied"
        );
        assert_eq!(acquire_error(io::ErrorKind::Other.into()).code, "io");
    }

    #[test]
    fn queued_open_keeps_the_handle_pinned_by_the_probe() {
        use crate::viewport::{Opened, Readers};
        let dir = crate::store::testing::scratch("queued-grant");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let readers = Readers::default();
        let seeded = readers.inert_pdf_pages(path.clone(), vec![]);
        let grant = Grant::acquire(path).unwrap();
        let pin = grant.handle.clone();
        let opened = Opened::from_grant(grant, None, readers, None).unwrap();
        assert!(Arc::ptr_eq(&pin, &opened.grant().handle));
        drop((opened, pin, seeded));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn path_aliases_share_one_identity_and_equal_size_replacement_invalidates_the_old_grant() {
        let dir = crate::store::testing::scratch("source-grant");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"first").unwrap();
        let alias = dir.join("alias.pdf");
        fs::hard_link(&path, &alias).unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        assert_eq!(
            Grant::acquire(alias.clone()).unwrap().standing(&grant),
            Standing::Unproven
        );
        grant.recheck().unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        let replacement = Grant::acquire(path).unwrap();
        assert_eq!(replacement.standing(&grant), Standing::Other);
        assert_eq!(grant.recheck().unwrap_err().code, "revision");
        assert!(Grant::acquire(dir.clone()).is_err());
        drop((grant, replacement));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A network drive can number no file, or number one file anew each time.
    #[test]
    fn without_stable_file_ids_the_name_size_and_times_tell_another_version() {
        use Standing::{Other, Unproven};
        let dir = crate::store::testing::scratch("grant-without-ids");
        let (path, other) = (dir.join("sample.pdf"), dir.join("other.pdf"));
        fs::write(&path, b"first").unwrap();
        fs::write(&other, b"other").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let numbered = |path: &Path, ino: u64| {
            let mut grant = Grant::acquire(path.to_owned()).unwrap();
            grant.source.ino = ino;
            grant.seen = Version::of(&grant.handle, &grant.source);
            grant.is_renumbered = ino != 0;
            grant
        };
        let seen = numbered(&path, 0);
        // The baseline of a Save names no last change.
        let standing = |grant: Grant, version: &str| {
            let seen = Version {
                witness: version.into(),
                lasts: true,
            };
            grant.version_of(&path, &seen)
        };
        for version in [seen.version().to_owned(), seen.fact()] {
            assert_eq!(standing(numbered(&path, 0), &version), Unproven);
            let spelled = dir.join(".").join("sample.pdf");
            assert_eq!(standing(numbered(&spelled, 0), &version), Unproven);
            // Another file of the same size and time.
            assert_eq!(standing(numbered(&other, 0), &version), Other);
        }
        let (first, second) = (numbered(&path, 7), numbered(&path, 8));
        assert_eq!(standing(second.clone(), first.version()), Unproven);
        assert_eq!(standing(second.clone(), &first.fact()), Unproven);
        assert_eq!(standing(numbered(&other, 8), first.version()), Other);

        fs::write(&path, b"longer than before").unwrap();
        for ino in [0, 7, 8] {
            assert_eq!(standing(numbered(&path, ino), seen.version()), Other);
            assert_eq!(standing(numbered(&path, ino), first.version()), Other);
        }
        drop((seen, first, second));
        fs::remove_dir_all(dir).unwrap();
    }

    /// The window compares a chosen file with every open one. The drive of any can be gone by then.
    #[test]
    fn a_comparison_asks_no_drive() {
        // The folder for temporary files can itself lie behind a link.
        let dir = crate::store::testing::scratch("grant-of-a-lost-drive");
        let dir = fsio::resolve_destination(&dir).unwrap();
        let folder = dir.join("folder");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("sample.pdf");
        fs::write(&path, b"first").unwrap();
        let granted = |path: PathBuf| {
            let mut grant = Grant::acquire(path).unwrap();
            grant.source.ino = 0;
            grant.seen = Version::of(&grant.handle, &grant.source);
            grant
        };
        let opened = granted(path.clone());
        let spelled = granted(folder.join("..").join("folder").join("sample.pdf"));
        fs::rename(&folder, dir.join("gone")).unwrap();
        assert_eq!(spelled.standing(&opened), Standing::Unproven);
        assert_eq!(opened.standing(&spelled), Standing::Unproven);
        assert!(spelled.names(&path));
        assert!(!spelled.names(&dir.join("gone").join("sample.pdf")));
        drop((opened, spelled));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A disk with stable ids: the same size and time do not make another file the same one.
    #[test]
    fn a_replacement_of_the_same_size_and_time_is_another_version() {
        let dir = crate::store::testing::scratch("grant-same-size-and-time");
        let (path, other) = (dir.join("sample.pdf"), dir.join("other.pdf"));
        fs::write(&path, b"first").unwrap();
        let opened = Grant::acquire(path.clone()).unwrap();
        fs::write(&other, b"other").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        fs::rename(&other, &path).unwrap();
        let now = Grant::acquire(path.clone()).unwrap();
        assert_eq!(now.standing(&opened), Standing::Other);
        drop((opened, now));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Other bytes in the same file, with its size and time put back: only the time of the last change can
    /// tell, and only where the first look can be trusted to show every later one.
    #[test]
    fn only_a_trusted_time_of_the_last_change_proves_a_version() {
        use crate::store::drill::testing;
        let dir = crate::store::testing::scratch("grant-rewritten-in-place");
        let path = dir.join("sample.pdf");
        fs::write(&path, b"first").unwrap();
        let fresh = Grant::acquire(path.clone()).unwrap();
        let again = Grant::acquire(path.clone()).unwrap();
        assert_eq!(again.standing(&fresh), Standing::Unproven, "just changed");

        testing::let_time_pass();
        let opened = Grant::acquire(path.clone()).unwrap();
        let again = Grant::acquire(path.clone()).unwrap();
        assert_eq!(again.standing(&opened), Standing::Same);
        testing::no_file_ids();
        let unnumbered = Grant::acquire(path.clone()).unwrap();
        assert!(!unnumbered.lasts());
        testing::clear();

        // The clock of a volume moves in steps.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, b"other").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let now = Grant::acquire(path.clone()).unwrap();
        assert_eq!(now.fact(), opened.fact());
        assert_eq!(now.standing(&opened), Standing::Unproven);
        drop((fresh, again, opened, unnumbered, now));
        fs::remove_dir_all(dir).unwrap();
    }
}
