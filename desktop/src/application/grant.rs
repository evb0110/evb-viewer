//! A read grant names one regular local file selected by the user. Hold the
//! handle for this document's lifetime. Recheck both the name and the handle
//! before crossing into another engine job, even when size and mtime match.
use crate::{
    bounded_json::{is_place, shown},
    engine::Error,
    store::witness,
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
    /// The `witness::approval` of the file as it was granted.
    version: String,
    /// The `content-v2` fact of the bytes, if this app has just written the file. Nothing that is already
    /// open serves such a grant: it can hold other bytes, and no name, size, time or file id proves that it
    /// does not. A later open of the name has an ordinary grant and joins the last reader again.
    written: Option<Arc<str>>,
    /// The kind of this open file, even if its name has no recognized ending.
    pub(crate) format: Option<&'static str>,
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
        if !fs::metadata(&path)
            .map_err(|error| acquire_error(&path, error))?
            .is_file()
        {
            return Err(Error::new("invalid-source", "Choose a document file"));
        }
        let handle = Arc::new(File::open(&path).map_err(|error| acquire_error(&path, error))?);
        let source = witness::stat(&handle)?;
        let version = witness::approval_of(&handle, &source);
        let format = match super::ending(&path) {
            Some(ending) => Some(ending),
            None => super::read_format(&handle).map_err(|error| acquire_error(&path, error))?,
        };
        Ok(Self {
            format,
            path,
            handle,
            source,
            version,
            written: None,
        })
    }

    /// This app has just written the file, with the bytes `content` names.
    pub(crate) fn just_written(mut self, content: &str) -> Self {
        self.written = Some(content.into());
        self
    }

    pub(crate) fn written(&self) -> Option<&str> {
        self.written.as_deref()
    }

    pub(crate) fn is_djvu(&self) -> bool {
        matches!(self.format, Some("djvu" | "djv"))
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
        let (own, new) = (self.source.told_ino(), other.source.told_ino());
        if own == 0 || new == 0 {
            return self.path == other.path;
        }
        (self.source.dev, own) == (other.source.dev, new)
    }

    /// Match an unpinned destination against the file selected by this grant.
    pub fn names(&self, path: &Path) -> bool {
        witness::path_stat(path).ok().flatten().is_some_and(|stat| {
            if self.source.told_ino() == 0 || stat.told_ino() == 0 {
                self.path == path
            } else {
                (self.source.dev, self.source.told_ino()) == (stat.dev, stat.told_ino())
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
fn acquire_error(path: &Path, error: io::Error) -> Error {
    use crate::application::online;
    if matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    ) {
        return Error::new("disk-full", error);
    }
    if online::cloud_io_code(&error) == Some("permission-denied") {
        return Error::new("permission-denied", error);
    }
    if online::is_online_only_failure(path, &error) {
        return Error::new("online-only", error);
    }
    let code = match error.kind() {
        io::ErrorKind::NotFound => "not-found",
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => "permission-denied",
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
        let missing = dir.path().join("missing.pdf");
        let error = Grant::acquire(missing.clone()).err().unwrap();
        assert_eq!(error.code, "not-found");
        assert_eq!(
            acquire_error(&missing, io::ErrorKind::PermissionDenied.into()).code,
            "permission-denied"
        );
        assert_eq!(
            acquire_error(&missing, io::ErrorKind::Other.into()).code,
            "io"
        );
    }

    #[test]
    fn an_online_only_file_failure_is_reported_as_online_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("placeholder.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let _online = crate::application::online::FakeOnline::mark(&path);
        assert_eq!(
            acquire_error(&path, io::ErrorKind::TimedOut.into()).code,
            "online-only"
        );
        assert_eq!(acquire_error(&path, io::ErrorKind::Other.into()).code, "io");
        assert_eq!(
            acquire_error(&path, io::ErrorKind::NotFound.into()).code,
            "not-found"
        );
    }

    #[test]
    fn online_only_file_hitting_storage_full_readonly_or_permission_denied_is_not_online_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("placeholder.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let _online = crate::application::online::FakeOnline::mark(&path);
        assert_eq!(
            acquire_error(&path, io::ErrorKind::StorageFull.into()).code,
            "disk-full"
        );
        assert_eq!(
            acquire_error(&path, io::ErrorKind::QuotaExceeded.into()).code,
            "disk-full"
        );
        assert_ne!(
            acquire_error(&path, io::ErrorKind::ReadOnlyFilesystem.into()).code,
            "online-only"
        );
        assert_eq!(
            acquire_error(&path, io::ErrorKind::PermissionDenied.into()).code,
            "permission-denied"
        );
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
