//! A read grant names one regular local file selected by the user. Hold the
//! handle for this document's lifetime. Recheck both the name and the handle
//! before crossing into another engine job, even when size and mtime match.
use crate::{
    bounded_json::{is_place, shown},
    engine::Error,
    store::witness,
};
use sha2::{Digest, Sha256};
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
    #[cfg(windows)]
    read_lock: Arc<std::sync::Mutex<()>>,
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
            #[cfg(windows)]
            read_lock: Arc::new(std::sync::Mutex::new(())),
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

    /// Computes the SHA-256 hex digest from this grant's pinned file handle,
    /// returning `Ok(None)` if the handle or pathname no longer matches the
    /// granted identity before or after reading.
    pub(crate) fn verified_sha256(&self) -> io::Result<Option<String>> {
        if self.recheck().is_err() {
            return Ok(None);
        }
        let before = witness::stat(&self.handle)?;
        if before.fact() != self.source.fact()
            || witness::approval_of(&self.handle, &before) != self.version
        {
            return Ok(None);
        }
        let Some(hash) = self.hash_pinned_handle(before.size)? else {
            return Ok(None);
        };
        if self.recheck().is_err() {
            return Ok(None);
        }
        let after = witness::stat(&self.handle)?;
        if after.fact() != self.source.fact()
            || after.ctime_ns != before.ctime_ns
            || witness::approval_of(&self.handle, &after) != self.version
        {
            return Ok(None);
        }
        Ok(Some(hash))
    }

    fn hash_pinned_handle(&self, expected_size: u64) -> io::Result<Option<String>> {
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut offset = 0u64;
        #[cfg(windows)]
        let _guard = self.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let n = read_handle_at(&self.handle, &mut buf, offset)?;
            if n == 0 {
                break;
            }
            offset = offset.saturating_add(n as u64);
            if offset > expected_size {
                return Ok(None);
            }
            hasher.update(&buf[..n]);
        }
        if offset != expected_size {
            return Ok(None);
        }
        Ok(Some(witness::hex(&hasher.finalize())))
    }
}

#[cfg(unix)]
fn read_handle_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    loop {
        match file.read_at(buf, offset) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

#[cfg(windows)]
fn read_handle_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

#[cfg(not(any(unix, windows)))]
fn read_handle_at(_file: &File, _buf: &mut [u8], _offset: u64) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no positional file reads on this platform",
    ))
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

    #[test]
    fn verified_sha256_hashes_pinned_handle_and_rejects_replacement_or_in_place_edit() {
        let dir = crate::store::testing::scratch("grant-verified-sha256");
        let path_a = dir.join("book.pdf");
        let path_b = dir.join("other.pdf");
        fs::write(&path_a, b"%PDF-1.4\n% doc A\n").unwrap();
        let mtime = fs::metadata(&path_a).unwrap().modified().unwrap();
        let grant_a = Grant::acquire(path_a.clone()).unwrap();
        let expected_a = crate::preview_cache::hash_file(&path_a).unwrap();
        assert_eq!(
            grant_a.verified_sha256().unwrap().as_deref(),
            Some(expected_a.as_str())
        );

        // Atomic replacement with equal length and equal mtime still invalidates the grant.
        fs::write(&path_b, b"%PDF-1.4\n% doc B\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path_b)
            .and_then(|file| file.set_modified(mtime))
            .unwrap();
        #[cfg(windows)]
        fs::rename(&path_a, dir.join("displaced.pdf")).unwrap();
        fs::rename(&path_b, &path_a).unwrap();
        assert_eq!(grant_a.verified_sha256().unwrap(), None);

        // In-place edit of a freshly acquired grant also invalidates verified hashing.
        let grant_b = Grant::acquire(path_a.clone()).unwrap();
        assert_eq!(
            grant_b.verified_sha256().unwrap().as_deref(),
            Some(crate::preview_cache::hash_file(&path_a).unwrap().as_str())
        );
        fs::write(&path_a, b"%PDF-1.4\n% doc B edited in place\n").unwrap();
        assert_eq!(grant_b.verified_sha256().unwrap(), None);

        drop((grant_a, grant_b));
        fs::remove_dir_all(dir).unwrap();
    }
}
