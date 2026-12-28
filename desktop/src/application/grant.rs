//! A read grant names one regular local file selected by the user. Hold the
//! handle for this document's lifetime. Recheck both the name and the handle
//! before crossing into another engine job, even when size and mtime match.
use crate::{
    bounded_json::{is_place, shown},
    engine::Error,
    store::{fsio, held, witness},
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
    pub(crate) lasting: bool,
    proof: Arc<std::sync::OnceLock<(String, String)>>,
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
        #[cfg(test)]
        crate::store::drill::point("grant-acquired")?;
        let handle = File::open(&path).map_err(|error| acquire_error(&path, error))?;
        let source = witness::stat(&handle)?;
        let (version, lasting) = witness::open_approval(&handle, &source);
        let real = fsio::resolve_destination(&path)?;
        let format = match super::ending(&path) {
            Some(ending) => Some(ending),
            None => super::read_format(&handle).map_err(|error| acquire_error(&path, error))?,
        };
        Ok(Self {
            format,
            path,
            real,
            handle: Arc::new(held::held(handle)),
            source,
            version,
            lasting,
            proof: Default::default(),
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

    /// On the open worker, before consulting the reader registry. The same
    /// bounded read also supplies the editor's opened-content witness.
    pub(crate) fn prepare_reader(&self) -> Result<(), Error> {
        if !self.is_djvu()
            && self.proof.get().is_none()
            && self.source.size <= crate::workspace::document::CONTENT_AT_OPEN_BYTES
        {
            let digests = witness::reader_proof(&self.path, &self.version)?
                .ok_or_else(|| Error::new("revision", "The file changed while opening"))?;
            let _ = self.proof.set(digests);
        }
        Ok(())
    }

    pub(crate) fn digests(&self) -> Option<&(String, String)> {
        self.proof.get()
    }

    pub(crate) fn may_reuse(&self, next: &Grant) -> bool {
        self.version == next.version
            && (Arc::ptr_eq(&self.handle, &next.handle)
                || self.is_djvu()
                || self.lasting && next.lasting
                || self.digests().is_some() && self.digests() == next.digests())
    }

    /// A linked view can resume its own reader after a rename away and back.
    /// Both the old handle and the current name must still hold the original bytes.
    pub(crate) fn returned(&self, next: &Grant) -> bool {
        self.path == next.path
            && self.source.told_ino() != 0
            && self.fact() == next.fact()
            && self.digests().is_some()
            && next.prepare_reader().is_ok()
            && self.digests() == next.digests()
            && witness::approval_of_file(&self.handle).is_ok_and(|now| now == next.version)
    }

    pub(crate) fn accept_reader(&self) -> Result<(), Error> {
        if witness::approval(&self.path)?.as_deref() != Some(self.version())
            || witness::approval_of_file(&self.handle)? != self.version
        {
            return Err(Error::new("revision", "The file changed while opening"));
        }
        Ok(())
    }

    pub fn same_document(&self, other: &Grant) -> bool {
        let (own, new) = (self.source.told_ino(), other.source.told_ino());
        if own == 0 || new == 0 {
            return self.path == other.path;
        }
        (self.source.dev, own) == (other.source.dev, new)
    }

    /// Whether this file is the one an unpinned document at `path` has in `version`. The window thread
    /// asks for every open document, so no file is touched: the drive of any of them can hang.
    pub fn names(&self, path: &Path, version: Option<&str>) -> bool {
        let fact = self.fact();
        [&self.path, &self.real]
            .into_iter()
            .any(|own| one_file(own, Some(&fact), path, version))
    }

    /// Whether `version` is known to be of another file, whatever their names. Some volumes give a file a new id
    /// when it is renamed.
    pub(crate) fn is_another_file(&self, version: Option<&str>) -> bool {
        let fact = self.fact();
        let ids = (witness::file_id(&fact), version.and_then(witness::file_id));
        matches!(ids, (Some(own), Some(other)) if own != other)
            && !witness::renumbered(Some(&fact), version)
    }

    pub(crate) fn check_picture(&self) -> Result<(), Error> {
        self.recheck()?;
        if witness::approval(&self.path)?.as_deref() != Some(self.version()) {
            return Err(Error::new("revision", "The picture changed while opening."));
        }
        Ok(())
    }

    // The engine accepts paths. Give it a private snapshot of the granted revision.
    pub(crate) fn copy_picture(&self, path: &Path, stop: &crate::jobs::Stop) -> Result<(), Error> {
        use std::io::{Read, Seek, Write};
        let pin = held::Held::new(self.handle.try_clone()?);
        let mut input = pin.bytes()?;
        input.rewind()?;
        let mut output = File::create_new(path)?;
        let mut buffer = vec![0; 256 * 1024];
        loop {
            if stop.stopped() {
                return Err(Error::new("cancelled", "Open cancelled"));
            }
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count])?;
        }
        self.check_picture()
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
    fn viewed_picture_snapshot_rejects_replacement_during_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("scan.tif");
        let input = dir.path().join("engine.tif");
        fs::write(&image, b"granted revision").unwrap();
        let grant = Grant::acquire(image.clone()).unwrap();
        grant
            .copy_picture(&input, &crate::jobs::Stop::default())
            .unwrap();
        fs::rename(&image, dir.path().join("old.pdf")).unwrap();
        fs::write(&image, b"newer version!!!").unwrap();
        assert_eq!(fs::read(input).unwrap(), b"granted revision");
        assert_eq!(grant.check_picture().unwrap_err().code, "revision");
    }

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
