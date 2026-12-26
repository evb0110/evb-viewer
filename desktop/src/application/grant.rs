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
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct Grant {
    pub path: PathBuf,
    handle: Arc<File>,
    read_lock: Arc<Mutex<()>>,
    source: witness::Stat,
    /// The `witness::approval` of the file as it was granted.
    version: String,
    /// The `content-v2` fact of the bytes, if this app has just written the file. Nothing that is already
    /// open serves such a grant: it can hold other bytes, and no name, size, time or file id proves that it
    /// does not. A later open of the name has an ordinary grant and joins the last reader again.
    written: Option<Arc<str>>,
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
        let version = witness::approval_of(&handle, &source);
        Ok(Self {
            path,
            handle,
            read_lock: Arc::new(Mutex::new(())),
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

    /// Streams the granted file handle from byte 0 into `on_chunk`, failing with
    /// `InvalidData` if the handle or its path no longer matches this grant
    /// before or after the read.
    pub(crate) fn read_verified(&self, mut on_chunk: impl FnMut(&[u8])) -> io::Result<()> {
        let changed = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "document changed before preview cache hash completed",
            )
        };
        self.recheck().map_err(|_| changed())?;
        let _guard = self.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = &*self.handle;
        file.seek(SeekFrom::Start(0))?;
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            on_chunk(&buf[..n]);
        }
        if total != self.source.size {
            return Err(changed());
        }
        self.recheck().map_err(|_| changed())?;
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
