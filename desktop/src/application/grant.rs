//! A read grant names one regular local file selected by the user. Hold the
//! handle for this document's lifetime. Recheck both the name and the handle
//! before crossing into another engine job, even when size and mtime match.
use crate::{engine::Error, store::witness};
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
    /// The `witness::approval` of the file as it was granted.
    version: String,
}

impl Grant {
    pub fn acquire(path: PathBuf) -> Result<Self, Error> {
        if path.to_str().is_none() {
            return Err(Error::new(
                "invalid-source",
                "The file path is not valid UTF-8",
            ));
        }
        if !fs::metadata(&path).map_err(acquire_error)?.is_file() {
            return Err(Error::new("invalid-source", "Choose a document file"));
        }
        let handle = Arc::new(File::open(&path).map_err(acquire_error)?);
        let source = witness::stat(&handle)?;
        let version = witness::approval_of(&handle, &source);
        Ok(Self {
            path,
            handle,
            source,
            version,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.source.size == 0
    }

    pub(crate) fn fact(&self) -> String {
        self.source.fact()
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    /// Whether both name one file, whatever its version.
    pub fn same_document(&self, other: &Grant) -> bool {
        if self.source.ino == 0 || other.source.ino == 0 {
            return self.path == other.path;
        }
        (self.source.dev, self.source.ino) == (other.source.dev, other.source.ino)
    }

    /// Whether this file is the `version` (a witness or an `approval`) that was last seen at `path`: the
    /// same file, whatever its name is now, and unchanged since. A volume without stable file ids proves
    /// that by the name, size and times.
    pub fn is_version(&self, path: &Path, version: &str) -> bool {
        let fact = self.source.fact();
        let known = witness::approved_fact(version).unwrap_or(version);
        if self.source.ino != 0 && witness::same(Some(&fact), Some(known)) {
            return true;
        }
        witness::same_version(Some(&fact), Some(known))
            && self.is_at(path)
            && (self.source.ino == 0
                || witness::file_id(known).is_none()
                || witness::same_change(&self.version, version)
                || self.is_renumbered())
    }

    /// Whether this file was chosen under the name `path`, spelled another way or through a link.
    fn is_at(&self, path: &Path) -> bool {
        self.path == path
            || matches!(
                (fs::canonicalize(&self.path), fs::canonicalize(path)),
                (Ok(own), Ok(other)) if own == other
            )
    }

    /// Whether the volume gives the unchanged file another id each time it is asked.
    fn is_renumbered(&self) -> bool {
        let now = witness::path_fact(&self.path).ok().flatten();
        witness::renumbered(now.as_deref(), Some(&self.source.fact()))
    }

    /// Match an unpinned destination against the file selected by this grant, whatever its version.
    pub fn names(&self, path: &Path) -> bool {
        witness::path_stat(path).ok().flatten().is_some_and(|stat| {
            if self.source.ino == 0 || stat.ino == 0 {
                self.path == path
            } else {
                (self.source.dev, self.source.ino) == (stat.dev, stat.ino)
            }
        })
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
        assert!(
            Grant::acquire(alias.clone())
                .unwrap()
                .is_version(&path, grant.version())
        );
        grant.recheck().unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        let replacement = Grant::acquire(path).unwrap();
        assert!(!replacement.is_version(&grant.path, grant.version()));
        assert_eq!(grant.recheck().unwrap_err().code, "revision");
        assert!(Grant::acquire(dir.clone()).is_err());
        drop((grant, replacement));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A network drive can number no file, or number one file anew each time.
    #[test]
    fn without_stable_file_ids_the_name_size_and_times_tell_a_version() {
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
            grant.version = witness::approval_of(&grant.handle, &grant.source);
            grant
        };
        let seen = numbered(&path, 0);
        // The baseline of a Save names no last change.
        for version in [seen.version().to_owned(), seen.fact()] {
            assert!(numbered(&path, 0).is_version(&path, &version));
            assert!(numbered(&dir.join(".").join("sample.pdf"), 0).is_version(&path, &version));
            // Another file of the same size and time.
            assert!(!numbered(&other, 0).is_version(&path, &version));
        }
        let (first, second) = (numbered(&path, 7), numbered(&path, 8));
        assert!(second.is_version(&path, first.version()));
        assert!(
            second.is_version(&path, &first.fact()),
            "numbered anew each time"
        );
        assert!(!numbered(&other, 8).is_version(&path, first.version()));

        fs::write(&path, b"longer than before").unwrap();
        for ino in [0, 7, 8] {
            assert!(!numbered(&path, ino).is_version(&path, seen.version()));
            assert!(!numbered(&path, ino).is_version(&path, first.version()));
        }
        drop((seen, first, second));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A disk with stable ids: the same size and time do not make another file the same one.
    #[test]
    fn a_replacement_of_the_same_size_and_time_is_another_version() {
        let dir = crate::store::testing::scratch("grant-same-size-and-time");
        let (path, other) = (dir.join("sample.pdf"), dir.join("other.pdf"));
        fs::write(&path, b"first").unwrap();
        let opened = Grant::acquire(path.clone()).unwrap();
        // The system counts changes in steps of a few milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&other, b"other").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        fs::rename(&other, &path).unwrap();
        let now = Grant::acquire(path.clone()).unwrap();
        assert!(!now.is_version(&path, opened.version()));
        assert!(!now.is_version(&path, &opened.fact()));
        drop((opened, now));
        fs::remove_dir_all(dir).unwrap();
    }
}
