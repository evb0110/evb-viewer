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
    /// `path` as the store spells a destination.
    real: PathBuf,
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
        let handle = File::open(&path).map_err(acquire_error)?;
        let source = witness::stat(&handle)?;
        let version = witness::approval_of(&handle, &source);
        let real = fsio::resolve_destination(&path)?;
        Ok(Self {
            path,
            real,
            handle: Arc::new(pinned(handle)),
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

    pub fn same_document(&self, other: &Grant) -> bool {
        if self.source.ino == 0 || other.source.ino == 0 {
            return self.path == other.path;
        }
        (self.source.dev, self.source.ino) == (other.source.dev, other.source.ino)
    }

    /// Whether this file is the one an unpinned document at `path` has in `version`. The window thread
    /// asks for every open document, so no file is touched: the drive of any of them can hang.
    pub fn names(&self, path: &Path, version: Option<&str>) -> bool {
        let fact = self.fact();
        [&self.path, &self.real]
            .into_iter()
            .any(|own| one_file(own, Some(&fact), path, version))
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

/// Whether two names are known to lead to one file: they are the same name, or were found to lead to the same
/// version. A file with the id alone may have taken it over from a deleted one.
pub(crate) fn one_file(
    path: &Path,
    version: Option<&str>,
    other: &Path,
    other_version: Option<&str>,
) -> bool {
    if path == other {
        return true;
    }
    let id = |version: Option<&str>| witness::file_id(version?);
    let named = path.file_name().is_some() && path.file_name() == other.file_name();
    id(version).is_some()
        && id(version) == id(other_version)
        && (named || witness::same(version, other_version))
}

// Classify only failures to acquire the selected file. A missing helper
// or an unreadable scratch directory must not blame that file.
/// The same file, held in a way that its drive need not be told of when the handle closes. Every process the app
/// starts closes its copies of our handles first. On a silent drive no engine would start any more, not even for a
/// document on another disk.
#[cfg(target_os = "linux")]
fn pinned(file: File) -> File {
    use std::os::{fd::AsRawFd as _, unix::fs::OpenOptionsExt as _};
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .unwrap_or(file)
}

#[cfg(not(target_os = "linux"))]
fn pinned(file: File) -> File {
    file
}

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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_held_file_needs_no_answer_of_its_drive_to_close() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        fs::write(&path, b"first").unwrap();
        let grant = Grant::acquire(path.clone()).unwrap();
        // SAFETY: the descriptor is open.
        let flags = unsafe { libc::fcntl(grant.handle.as_raw_fd(), libc::F_GETFL) };
        assert_ne!(flags & libc::O_PATH, 0);
        // It still is that very file.
        grant.recheck().unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        assert_eq!(grant.recheck().unwrap_err().code, "revision");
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
        assert!(grant.same_document(&Grant::acquire(alias).unwrap()));
        grant.recheck().unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        let replacement = Grant::acquire(path).unwrap();
        assert!(!grant.same_document(&replacement));
        assert_eq!(grant.recheck().unwrap_err().code, "revision");
        assert!(Grant::acquire(dir.clone()).is_err());
        drop((grant, replacement));
        fs::remove_dir_all(dir).unwrap();
    }
}
