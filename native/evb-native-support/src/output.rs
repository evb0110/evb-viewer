use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use crate::{NativeError, NativeErrorCode};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const WITNESS_SAMPLE_BYTES: usize = 64 * 1024;

fn create_exclusive_temporary_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    options.open(path)
}

fn open_existing_temporary_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    options.open(path)
}

fn open_destination_without_following_symlinks(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    options.open(path)
}

/// Owns an unpublished sibling file until it is durably replaced into place.
///
/// An output destination may be the same path as an input or a hard link to an
/// input. Staging never truncates the destination. Publication replaces only
/// the destination directory entry, so other hard links keep the old bytes.
/// A failed or dropped output leaves every existing alias unchanged.
pub struct AtomicOutput {
    file: Option<File>,
    temporary_path: PathBuf,
    temporary_ownership: TemporaryOwnership,
    destination_path: PathBuf,
    destination_state: Option<DestinationState>,
    published: bool,
}

enum TemporaryOwnership {
    Unowned,
    Owned(Option<FileIdentity>),
}

struct DestinationState {
    permissions: fs::Permissions,
    witness: PathRevisionWitness,
}

struct DestinationSnapshot {
    identity: Option<FileIdentity>,
    length: u64,
    modified: Option<std::time::SystemTime>,
    sample: Vec<u8>,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(unix)]
    mode: u32,
}

/// Keeps one regular-file revision admitted across a path-backed native operation.
///
/// The witness retains the admitted file descriptor and compares it with a
/// fresh open of the same path. Its samples are bounded, so admission does not
/// become proportional to a multi-gigabyte input.
pub struct PathRevisionWitness {
    file: File,
    path: PathBuf,
    snapshot: DestinationSnapshot,
}

impl PathRevisionWitness {
    pub fn capture(path: &Path) -> io::Result<Self> {
        let path_metadata = fs::symlink_metadata(path)?;
        if !path_metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Revision witness path must be a regular file, not a symlink",
            ));
        }
        let file = open_destination_without_following_symlinks(path)?;
        let snapshot = capture_destination_snapshot(&file)?;
        let witness = Self {
            file,
            path: path.to_path_buf(),
            snapshot,
        };
        witness.assert_current()?;
        Ok(witness)
    }

    pub fn assert_current(&self) -> io::Result<()> {
        let path_metadata = fs::symlink_metadata(&self.path)?;
        if !path_metadata.file_type().is_file() {
            return Err(io::Error::other(
                "Revision witness path changed into a symlink or non-file",
            ));
        }
        let path_file = open_destination_without_following_symlinks(&self.path)?;
        let held_snapshot = capture_destination_snapshot(&self.file)?;
        let path_snapshot = capture_destination_snapshot(&path_file)?;
        if !destination_snapshots_match(&self.snapshot, &held_snapshot)
            || !destination_snapshots_match(&self.snapshot, &path_snapshot)
        {
            return Err(io::Error::other("Revision witness path changed"));
        }
        Ok(())
    }
}

impl AtomicOutput {
    pub fn create(destination: &Path) -> io::Result<Self> {
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        let file_name = destination
            .file_name()
            .map(|value| value.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed("output"));
        let destination_state = match fs::symlink_metadata(destination) {
            Ok(path_metadata) => {
                if !path_metadata.file_type().is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Atomic output destination must be a regular file, not a symlink",
                    ));
                }
                let witness = PathRevisionWitness::capture(destination)?;
                Some(DestinationState {
                    permissions: path_metadata.permissions(),
                    witness,
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // Keep the format extension last so confined tools (e.g. system qpdf)
        // can read the staged file under extension-based AppArmor policies.
        let extension = destination
            .extension()
            .map(|value| format!(".{}", value.to_string_lossy()))
            .unwrap_or_default();

        for _ in 0..128 {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temporary_path = parent.join(format!(
                ".{file_name}.evb-tmp-{}-{timestamp}-{sequence}{extension}",
                std::process::id()
            ));
            match create_exclusive_temporary_file(&temporary_path) {
                Ok(file) => {
                    let identity_result = file_identity(&file);
                    match identity_result {
                        Ok(identity) => {
                            return Ok(Self {
                                file: Some(file),
                                temporary_path,
                                temporary_ownership: TemporaryOwnership::Owned(identity),
                                destination_path: destination.to_path_buf(),
                                destination_state,
                                published: false,
                            });
                        }
                        Err(error) => {
                            // Close the handle by scope before unlinking so Windows can remove the
                            // temporary file (avoids `drop(file)` on wasm32's non-Drop `File` stub).
                            {
                                let _closed = file;
                            }
                            let _ = fs::remove_file(&temporary_path);
                            return Err(error);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Unable to create a unique sibling output file",
        ))
    }

    pub fn file_mut(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("Temporary output file is already closed"))
    }

    pub fn file(&self) -> io::Result<&File> {
        self.file
            .as_ref()
            .ok_or_else(|| io::Error::other("Temporary output file is already closed"))
    }

    /// Seeds the unpublished sibling with a filesystem clone or sparse copy.
    /// Returns `false` when neither is supported so callers can stream a copy.
    pub fn seed_from_path(&mut self, source: &Path) -> io::Result<bool> {
        self.seed_from_path_with_hooks(source, seed_file, || {}, || {})
    }

    #[cfg(test)]
    fn seed_from_path_after(
        &mut self,
        source: &Path,
        seeder: impl FnOnce(&Path, &Path) -> io::Result<bool>,
        after_seed: impl FnOnce(),
        before_restat: impl FnOnce(),
    ) -> io::Result<bool> {
        self.seed_from_path_with_hooks(source, seeder, after_seed, before_restat)
    }

    fn recreate_empty_temporary(&mut self) -> io::Result<()> {
        let file = create_exclusive_temporary_file(&self.temporary_path)?;
        let identity = match file_identity(&file) {
            Ok(identity) => identity,
            Err(error) => {
                // Close the handle by scope before unlinking so Windows can remove the
                // temporary file (avoids `drop(file)` on wasm32's non-Drop `File` stub).
                {
                    let _closed = file;
                }
                let _ = fs::remove_file(&self.temporary_path);
                return Err(error);
            }
        };
        self.temporary_ownership = TemporaryOwnership::Owned(identity);
        self.file = Some(file);
        Ok(())
    }

    fn seed_from_path_with_hooks(
        &mut self,
        source: &Path,
        seeder: impl FnOnce(&Path, &Path) -> io::Result<bool>,
        after_seed: impl FnOnce(),
        before_restat: impl FnOnce(),
    ) -> io::Result<bool> {
        self.file = None;
        self.temporary_ownership = TemporaryOwnership::Unowned;
        match fs::remove_file(&self.temporary_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let source_length = fs::metadata(source)?.len();

        let seeded = seeder(source, &self.temporary_path).unwrap_or(false);
        if !seeded {
            let _ = fs::remove_file(&self.temporary_path);
            self.recreate_empty_temporary()?;
            return Ok(false);
        }
        self.temporary_ownership = capture_path_ownership(&self.temporary_path);

        after_seed();
        let metadata = fs::symlink_metadata(&self.temporary_path)?;
        if !metadata.file_type().is_file() || metadata.len() != source_length {
            self.temporary_ownership = TemporaryOwnership::Unowned;
            fs::remove_file(&self.temporary_path)?;
            self.recreate_empty_temporary()?;
            return Ok(false);
        }
        #[cfg(unix)]
        let metadata = {
            let mut permissions = metadata.permissions();
            permissions.set_mode(permissions.mode() | 0o600);
            fs::set_permissions(&self.temporary_path, permissions)?;
            before_restat();
            fs::symlink_metadata(&self.temporary_path)?
        };
        #[cfg(not(unix))]
        before_restat();
        let mut file = open_existing_temporary_file(&self.temporary_path)?;
        let opened_metadata = file.metadata()?;
        if !opened_metadata.is_file()
            || opened_metadata.len() != source_length
            || opened_metadata.len() != metadata.len()
        {
            return Err(io::Error::other(
                "Seeded output changed before it could be opened",
            ));
        }
        file.seek(SeekFrom::End(0))?;
        self.temporary_ownership = TemporaryOwnership::Owned(file_identity(&file)?);
        self.file = Some(file);
        Ok(true)
    }

    pub fn temporary_path(&self) -> &Path {
        &self.temporary_path
    }

    pub fn publish(self) -> io::Result<()> {
        self.publish_after(|| {})
    }

    fn publish_after(mut self, before_replace: impl FnOnce()) -> io::Result<()> {
        let permissions = self
            .destination_state
            .as_ref()
            .map(|state| state.permissions.clone());
        let staged_metadata = {
            let file = self.file_mut()?;
            file.flush()?;
            file.sync_all()?;
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            file.metadata()?
        };
        before_replace();
        self.assert_destination_unchanged()?;
        self.assert_temporary_unchanged(&staged_metadata)?;
        self.file = None;
        replace_file_atomically(&self.temporary_path, &self.destination_path)?;
        self.published = true;
        sync_parent_directory(&self.destination_path);
        Ok(())
    }

    fn assert_temporary_unchanged(&self, staged_metadata: &fs::Metadata) -> io::Result<()> {
        let path_metadata = match fs::symlink_metadata(&self.temporary_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::other(
                    "Temporary output disappeared before publication",
                ));
            }
            Err(error) => return Err(error),
        };
        if !path_metadata.file_type().is_file() {
            return Err(io::Error::other(
                "Temporary output changed into a symlink or non-file before publication",
            ));
        }
        #[cfg(unix)]
        {
            if metadata_identity(&path_metadata) != metadata_identity(staged_metadata) {
                return Err(io::Error::other(
                    "Temporary output identity changed before publication",
                ));
            }
        }
        #[cfg(windows)]
        {
            let staged_identity = file_identity(self.file()?)?;
            let path_file = match open_destination_without_following_symlinks(&self.temporary_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(io::Error::other(
                        "Temporary output disappeared before publication",
                    ));
                }
                Err(error) => return Err(error),
            };
            let path_identity = file_identity(&path_file)?;
            if staged_identity != path_identity {
                return Err(io::Error::other(
                    "Temporary output identity changed before publication",
                ));
            }
        }
        if path_metadata.len() != staged_metadata.len() {
            return Err(io::Error::other(
                "Temporary output length changed before publication",
            ));
        }
        Ok(())
    }

    fn owns_temporary_path(&self) -> bool {
        match &self.temporary_ownership {
            TemporaryOwnership::Unowned => false,
            TemporaryOwnership::Owned(expected_identity) => {
                let Ok(metadata) = fs::symlink_metadata(&self.temporary_path) else {
                    return false;
                };
                if !metadata.file_type().is_file() {
                    return false;
                }
                let Some(expected_identity) = expected_identity else {
                    return true;
                };
                #[cfg(unix)]
                {
                    metadata_identity(&metadata) == *expected_identity
                }
                #[cfg(windows)]
                {
                    open_destination_without_following_symlinks(&self.temporary_path)
                        .and_then(|file| file_identity(&file))
                        .ok()
                        .flatten()
                        .as_ref()
                        == Some(expected_identity)
                }
                #[cfg(not(any(unix, windows)))]
                {
                    let _ = expected_identity;
                    true
                }
            }
        }
    }

    pub fn publish_if_unchanged(self) -> io::Result<()> {
        self.publish()
    }

    #[cfg(test)]
    fn publish_if_unchanged_after(self, before_replace: impl FnOnce()) -> io::Result<()> {
        self.publish_after(before_replace)
    }

    fn assert_destination_unchanged(&self) -> io::Result<()> {
        match (
            &self.destination_state,
            fs::symlink_metadata(&self.destination_path),
        ) {
            (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            (None, Ok(_)) => Err(io::Error::other(
                "Destination appeared during atomic output",
            )),
            (None, Err(error)) => Err(error),
            (Some(_), Err(error)) if error.kind() == io::ErrorKind::NotFound => Err(
                io::Error::other("Destination disappeared during atomic output"),
            ),
            (Some(_), Err(error)) => Err(error),
            (Some(_), Ok(metadata)) if !metadata.file_type().is_file() => Err(io::Error::other(
                "Destination changed into a symlink or non-file during atomic output",
            )),
            (Some(state), Ok(_)) => state.witness.assert_current(),
        }
    }
}

#[cfg(target_os = "linux")]
fn seed_file(source: &Path, destination: &Path) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;

    let mut source_file = File::open(source)?;
    let mut destination_file = create_exclusive_temporary_file(destination)?;
    let result = unsafe {
        libc::ioctl(
            destination_file.as_raw_fd(),
            libc::FICLONE as libc::c_ulong,
            source_file.as_raw_fd(),
        )
    };
    if result == 0 {
        return Ok(true);
    }

    // Without reflinks, copy data extents so staging sparse PDFs does not
    // turn holes into gigabytes of zero writes at every incremental save.
    destination_file.set_len(0)?;
    let length = source_file.metadata()?.len();
    copy_data_extents(&mut source_file, &mut destination_file, length)
}

/// Copies `source`'s data extents to the same offsets in an empty
/// `destination` and sizes it to `length`; `false` asks for a streamed copy.
#[cfg(target_os = "linux")]
fn copy_data_extents(
    source_file: &mut File,
    destination_file: &mut File,
    length: u64,
) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;

    let mut offset = 0;
    while offset < length {
        let data = unsafe {
            libc::lseek(
                source_file.as_raw_fd(),
                offset.try_into().map_err(io::Error::other)?,
                libc::SEEK_DATA,
            )
        };
        if data < 0 {
            return if io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
                destination_file.set_len(length).map(|()| true)
            } else {
                Ok(false)
            };
        }
        let hole = unsafe { libc::lseek(source_file.as_raw_fd(), data, libc::SEEK_HOLE) };
        if hole <= data || (data as u64) < offset || data as u64 >= length {
            return Ok(false);
        }
        let end = (hole as u64).min(length);
        source_file.seek(SeekFrom::Start(data as u64))?;
        destination_file.seek(SeekFrom::Start(data as u64))?;
        let bytes = end - data as u64;
        if io::copy(&mut (&mut *source_file).take(bytes), destination_file)? != bytes {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Sparse input changed during copy",
            ));
        }
        offset = end;
    }
    destination_file.set_len(length)?;
    Ok(true)
}

#[cfg(target_os = "macos")]
fn seed_file(source: &Path, destination: &Path) -> io::Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let destination = CString::new(destination.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    let result = unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), 0) };
    Ok(result == 0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn seed_file(_source: &Path, _destination: &Path) -> io::Result<bool> {
    Ok(false)
}

fn capture_destination_snapshot(file: &File) -> io::Result<DestinationSnapshot> {
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::other(
            "Atomic output destination is not a regular file",
        ));
    }
    let length = before.len();
    let sample_length = usize::try_from(length.min(WITNESS_SAMPLE_BYTES as u64))
        .map_err(|_| io::Error::other("Atomic output destination is too large to sample"))?;
    let last_offset = length.saturating_sub(sample_length as u64);
    let offsets = [0, last_offset / 2, last_offset];
    let mut sample = Vec::with_capacity(sample_length.saturating_mul(offsets.len()));
    let mut reader = file.try_clone()?;
    let mut previous_offset = None;
    for offset in offsets {
        if previous_offset == Some(offset) {
            continue;
        }
        previous_offset = Some(offset);
        reader.seek(SeekFrom::Start(offset))?;
        let start = sample.len();
        sample.resize(start + sample_length, 0);
        reader.read_exact(&mut sample[start..])?;
    }
    let after = file.metadata()?;
    let identity = file_identity(file)?;
    let before_snapshot =
        destination_snapshot_from_metadata(&before, identity.clone(), sample.clone());
    let after_snapshot = destination_snapshot_from_metadata(&after, identity, sample);
    if !destination_snapshots_match(&before_snapshot, &after_snapshot) {
        return Err(io::Error::other(
            "Destination changed while its atomic output witness was captured",
        ));
    }
    Ok(after_snapshot)
}

fn destination_snapshot_from_metadata(
    metadata: &fs::Metadata,
    identity: Option<FileIdentity>,
    sample: Vec<u8>,
) -> DestinationSnapshot {
    DestinationSnapshot {
        identity,
        length: metadata.len(),
        modified: metadata.modified().ok(),
        sample,
        #[cfg(unix)]
        changed: {
            use std::os::unix::fs::MetadataExt;
            (metadata.ctime(), metadata.ctime_nsec())
        },
        #[cfg(unix)]
        mode: {
            use std::os::unix::fs::MetadataExt;
            metadata.mode()
        },
    }
}

fn destination_snapshots_match(left: &DestinationSnapshot, right: &DestinationSnapshot) -> bool {
    left.identity == right.identity
        && left.length == right.length
        && left.modified == right.modified
        && left.sample == right.sample
        && {
            #[cfg(unix)]
            {
                left.changed == right.changed && left.mode == right.mode
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
}

impl Drop for AtomicOutput {
    fn drop(&mut self) {
        if !self.published {
            let should_remove = self.owns_temporary_path();
            self.file = None;
            if should_remove {
                let _ = fs::remove_file(&self.temporary_path);
            }
        }
    }
}

fn capture_path_ownership(path: &Path) -> TemporaryOwnership {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return TemporaryOwnership::Unowned;
    };
    if !metadata.file_type().is_file() {
        return TemporaryOwnership::Unowned;
    }
    #[cfg(unix)]
    {
        TemporaryOwnership::Owned(Some(metadata_identity(&metadata)))
    }
    #[cfg(windows)]
    {
        match open_destination_without_following_symlinks(path)
            .and_then(|file| file_identity(&file))
        {
            Ok(Some(identity)) => TemporaryOwnership::Owned(Some(identity)),
            _ => TemporaryOwnership::Unowned,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        TemporaryOwnership::Owned(None)
    }
}

/// Every input of an output operation, opened and checked before the output
/// is created. Consumers read the admitted descriptors themselves, so a path
/// replaced after admission is never read.
pub struct ValidatedInputFiles {
    files: Vec<File>,
}

impl ValidatedInputFiles {
    pub fn open(input_paths: &[PathBuf], output_path: &Path) -> Result<Self, NativeError> {
        let output_file = match File::open(output_path) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(native_io_error(error)),
        };
        if output_file
            .as_ref()
            .is_some_and(|file| file.metadata().is_ok_and(|metadata| !metadata.is_file()))
        {
            return Err(native_failure(format!(
                "Output is not a regular file: {}",
                output_path.display()
            )));
        }
        let output_identity = output_file
            .as_ref()
            .map(file_identity)
            .transpose()
            .map_err(native_io_error)?
            .flatten();
        let output_canonical = output_file
            .as_ref()
            .and_then(|_| fs::canonicalize(output_path).ok());

        let mut files = Vec::new();
        files
            .try_reserve_exact(input_paths.len())
            .map_err(|_| native_failure("Too many input files to validate"))?;

        for input_path in input_paths {
            let file = File::open(input_path).map_err(native_io_error)?;
            let metadata = file.metadata().map_err(native_io_error)?;
            if !metadata.is_file() {
                return Err(native_failure(format!(
                    "Input is not a regular file: {}",
                    input_path.display()
                )));
            }
            let input_identity = file_identity(&file).map_err(native_io_error)?;
            let aliases_output = output_identity
                .as_ref()
                .is_some_and(|output| input_identity.as_ref() == Some(output))
                || output_canonical.as_ref().is_some_and(|output| {
                    fs::canonicalize(input_path).ok().as_ref() == Some(output)
                });
            if aliases_output {
                return Err(native_failure(format!(
                    "Output aliases an input file: {}",
                    input_path.display()
                )));
            }
            files.push(file);
        }

        Ok(Self { files })
    }

    /// Hands each admitted descriptor, in input order, to its consumer. A
    /// descriptor closes once its consumer drops it, so an operation never
    /// holds a second descriptor per input.
    pub fn into_files(self) -> std::vec::IntoIter<File> {
        self.files.into_iter()
    }
}

pub fn write_bytes_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut output = AtomicOutput::create(path)?;
    output.file_mut()?.write_all(bytes)?;
    output.publish()
}

pub fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), Box<dyn Error>> {
    let mut output = AtomicOutput::create(path)?;
    serde_json::to_writer(output.file_mut()?, value)?;
    output.publish()?;
    Ok(())
}

fn native_io_error(error: io::Error) -> NativeError {
    NativeError::new(NativeErrorCode::Io, error.to_string())
}

fn native_failure(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::NativeFailure, message)
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct FileIdentity {
    volume: u64,
    index: u64,
}

#[cfg(unix)]
fn metadata_identity(metadata: &fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;

    FileIdentity {
        volume: metadata.dev(),
        index: metadata.ino(),
    }
}

#[cfg(unix)]
fn file_identity(file: &File) -> io::Result<Option<FileIdentity>> {
    Ok(Some(metadata_identity(&file.metadata()?)))
}

#[cfg(windows)]
fn file_identity(file: &File) -> io::Result<Option<FileIdentity>> {
    use std::{ffi::c_void, mem::MaybeUninit, os::windows::io::AsRawHandle};

    #[repr(C)]
    struct FileTime {
        _low: u32,
        _high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        _attributes: u32,
        _creation_time: FileTime,
        _last_access_time: FileTime,
        _last_write_time: FileTime,
        volume_serial_number: u32,
        _file_size_high: u32,
        _file_size_low: u32,
        _number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            file: *mut c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let mut information = MaybeUninit::<ByHandleFileInformation>::uninit();
    let result = unsafe {
        GetFileInformationByHandle(file.as_raw_handle().cast(), information.as_mut_ptr())
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    let information = unsafe { information.assume_init() };
    Ok(Some(FileIdentity {
        volume: u64::from(information.volume_serial_number),
        index: (u64::from(information.file_index_high) << 32)
            | u64::from(information.file_index_low),
    }))
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_file: &File) -> io::Result<Option<FileIdentity>> {
    // WASI does not currently expose a stable cross-platform file identity.
    // Native desktop targets use the Unix/Windows implementations above.
    Ok(None)
}

/// Replaces the destination's directory entry with the staged file.
///
/// On Windows, std's rename uses POSIX rename semantics where the file system
/// supports them, so the destination is replaced even while another handle,
/// such as a revision witness or a reader, still holds it open with delete
/// sharing. The classic MoveFileEx replacement refuses that case with "Access
/// is denied", which failed every publication over an existing output.
fn replace_file_atomically(temporary_path: &Path, destination_path: &Path) -> io::Result<()> {
    fs::rename(temporary_path, destination_path)
}

#[cfg(unix)]
fn sync_parent_directory(destination_path: &Path) {
    if let Some(parent) = destination_path.parent() {
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_destination_path: &Path) {}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        env, fs,
        io::{Read, Write},
        process,
        sync::{Arc, Barrier},
        thread,
    };
    // Only the POSIX write-failure fixtures (a closed Unix socket as the file) buffer.
    #[cfg(unix)]
    use std::io::BufWriter;

    use serde::Serializer;

    use super::*;

    #[test]
    fn failed_serialization_preserves_existing_output_and_cleans_temporary() {
        struct FailingValue;

        impl Serialize for FailingValue {
            fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                Err(serde::ser::Error::custom("intentional encoding failure"))
            }
        }

        let destination = test_path("serialization-failure");
        fs::write(&destination, b"existing-output").unwrap();

        let error = write_json_atomically(&destination, &FailingValue).unwrap_err();

        assert!(error.to_string().contains("intentional encoding failure"));
        assert_eq!(fs::read(&destination).unwrap(), b"existing-output");
        assert_no_sibling_temporary(&destination);
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn explicit_drop_removes_unpublished_temporary() {
        for extension in ["pdf", "PDF", "json", "png", ""] {
            let destination = test_path("drop").with_extension(extension);
            let output = AtomicOutput::create(&destination).unwrap();
            let temporary_path = output.temporary_path.clone();

            if !extension.is_empty() {
                // Confined tools such as Ubuntu's qpdf admit staged files by extension.
                assert_eq!(temporary_path.extension(), destination.extension());
            }
            assert_eq!(temporary_path.parent(), destination.parent());
            drop(output);

            assert!(!temporary_path.exists());
            assert!(!destination.exists());
            assert_no_sibling_temporary(&destination);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn extent_copy_keeps_separated_data_and_holes() {
        let source = test_path("extent-source");
        let destination = test_path("extent-destination");
        let mut source_file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&source)
            .unwrap();
        source_file.seek(SeekFrom::Start(1024 * 1024)).unwrap();
        source_file.write_all(b"first-extent").unwrap();
        source_file.seek(SeekFrom::Start(3 * 1024 * 1024)).unwrap();
        source_file.write_all(b"second-extent").unwrap();
        source_file.set_len(5 * 1024 * 1024).unwrap();
        let expected = fs::read(&source).unwrap();
        let mut destination_file = File::create(&destination).unwrap();

        assert!(copy_data_extents(
            &mut source_file,
            &mut destination_file,
            expected.len() as u64
        )
        .unwrap());

        assert_eq!(fs::read(&destination).unwrap(), expected);
        fs::remove_file(source).unwrap();
        fs::remove_file(destination).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn seeding_replaces_a_substituted_symlink_without_following_it() {
        use std::os::unix::fs::symlink;

        let source = test_path("clone-source");
        let destination = test_path("clone-destination");
        let victim = test_path("clone-victim");
        let mut source_file = File::create(&source).unwrap();
        source_file.seek(SeekFrom::Start(8192)).unwrap();
        source_file.write_all(b"source-bytes").unwrap();
        source_file.set_len(2 * 1024 * 1024).unwrap();
        let expected = fs::read(&source).unwrap();
        fs::write(&victim, b"victim-bytes").unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        fs::remove_file(output.temporary_path()).unwrap();
        symlink(&victim, output.temporary_path()).unwrap();

        let seeded = output.seed_from_path(&source).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
            // Require sparse output when the filesystem reports the leading hole.
            let source_file = File::open(&source).unwrap();
            if unsafe { libc::lseek(source_file.as_raw_fd(), 0, libc::SEEK_HOLE) } == 0 {
                assert!(seeded);
                assert!(
                    output.file().unwrap().metadata().unwrap().blocks() * 512
                        < expected.len() as u64
                );
            }
        }
        if seeded {
            assert_eq!(fs::read(output.temporary_path()).unwrap(), expected);
            output.file_mut().unwrap().write_all(b"append").unwrap();
            let mut appended = expected.clone();
            appended.extend_from_slice(b"append");
            assert_eq!(fs::read(output.temporary_path()).unwrap(), appended);
            assert_eq!(fs::read(&source).unwrap(), expected);
        }

        assert_eq!(fs::read(&victim).unwrap(), b"victim-bytes");
        assert!(fs::symlink_metadata(output.temporary_path())
            .unwrap()
            .file_type()
            .is_file());
        drop(output);
        fs::remove_file(source).unwrap();
        fs::remove_file(victim).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn writer_flush_failure_preserves_existing_output_and_cleans_temporary() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let destination = test_path("flush-failure");
        fs::write(&destination, b"existing-output").unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        let temporary_path = output.temporary_path.clone();
        let (stream, peer) = UnixStream::pair().unwrap();
        drop(peer);
        let descriptor: OwnedFd = stream.into();
        output.file = Some(File::from(descriptor));

        let flush_result = {
            let mut writer = BufWriter::new(output.file_mut().unwrap());
            writer.write_all(b"buffered replacement").unwrap();
            writer.flush()
        };
        assert!(flush_result.is_err());
        drop(output);
        assert_eq!(fs::read(&destination).unwrap(), b"existing-output");
        assert!(!temporary_path.exists());
        fs::remove_file(destination).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn writer_failure_preserves_hardlinked_input_and_cleans_temporary() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let input = test_path("flush-failure-alias-input");
        let destination = test_path("flush-failure-alias-output");
        fs::write(&input, b"existing-output").unwrap();
        fs::hard_link(&input, &destination).unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        let temporary_path = output.temporary_path.clone();
        let (stream, peer) = UnixStream::pair().unwrap();
        drop(peer);
        let descriptor: OwnedFd = stream.into();
        output.file = Some(File::from(descriptor));

        let flush_result = {
            let mut writer = BufWriter::new(output.file_mut().unwrap());
            writer.write_all(b"buffered replacement").unwrap();
            writer.flush()
        };
        assert!(flush_result.is_err());
        drop(output);
        assert_eq!(fs::read(&input).unwrap(), b"existing-output");
        assert_eq!(fs::read(&destination).unwrap(), b"existing-output");
        assert!(!temporary_path.exists());
        fs::remove_file(input).unwrap();
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn publish_failure_preserves_existing_destination() {
        let parent = test_path("publish-failure-dir");
        fs::create_dir(&parent).unwrap();
        let destination = parent.join("output");
        fs::write(&destination, b"existing-output").unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        let temporary_path = output.temporary_path.clone();
        output
            .file_mut()
            .unwrap()
            .write_all(b"complete-replacement")
            .unwrap();

        // Replace the staged file with a directory. The publish rename now
        // fails after the file has been flushed, which models a crash-window
        // failure at the final publication boundary.
        fs::remove_file(&temporary_path).unwrap();
        fs::create_dir(&temporary_path).unwrap();
        let publish_result = output.publish_if_unchanged();

        assert!(publish_result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"existing-output");
        fs::remove_dir(temporary_path).unwrap();
        fs::remove_file(destination).unwrap();
        fs::remove_dir(parent).unwrap();
    }

    #[test]
    fn concurrent_sibling_creation_is_unique() {
        let destination = Arc::new(test_path("concurrent"));
        let thread_count = 16;
        let start = Arc::new(Barrier::new(thread_count));
        let handles = (0..thread_count)
            .map(|_| {
                let destination = Arc::clone(&destination);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    AtomicOutput::create(&destination).unwrap()
                })
            })
            .collect::<Vec<_>>();
        let outputs = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        let paths = outputs
            .iter()
            .map(|output| output.temporary_path.clone())
            .collect::<HashSet<_>>();

        assert_eq!(paths.len(), thread_count);
        drop(outputs);
        assert_no_sibling_temporary(&destination);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_destination_contributes_to_temporary_name() {
        use std::os::unix::ffi::OsStringExt;

        let destination = env::temp_dir().join(std::ffi::OsString::from_vec(
            format!("evb-native-support-non-utf8-{}", process::id()).into_bytes(),
        ));
        let mut name = format!("page-{}-", process::id()).into_bytes();
        name.extend_from_slice(&[0xff, b'.', b'p', b'n', b'g']);
        let destination = destination.with_file_name(std::ffi::OsString::from_vec(name));
        let output = AtomicOutput::create(&destination).unwrap();

        assert!(output
            .temporary_path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(&format!("page-{}-�.png", process::id())));
        drop(output);
        assert_no_sibling_temporary(&destination);
    }

    #[test]
    fn rejects_same_file_and_hardlink_output_aliases() {
        let input = test_path("alias-input");
        let hardlink = test_path("alias-output");
        fs::write(&input, b"input").unwrap();

        let same_file_error = ValidatedInputFiles::open(std::slice::from_ref(&input), &input)
            .err()
            .unwrap();
        assert!(same_file_error
            .to_string()
            .contains("Output aliases an input"));

        fs::hard_link(&input, &hardlink).unwrap();
        let hardlink_error = ValidatedInputFiles::open(std::slice::from_ref(&input), &hardlink)
            .err()
            .unwrap();
        assert!(hardlink_error
            .to_string()
            .contains("Output aliases an input"));
        assert_eq!(fs::read(&input).unwrap(), b"input");
        assert_eq!(fs::read(&hardlink).unwrap(), b"input");
        fs::remove_file(input).unwrap();
        fs::remove_file(hardlink).unwrap();
    }

    #[test]
    fn retained_descriptor_survives_input_path_replacement() {
        let input = test_path("retained-input");
        let displaced = test_path("retained-displaced");
        let output = test_path("retained-output");
        fs::write(&input, b"validated-input").unwrap();
        let validated = ValidatedInputFiles::open(std::slice::from_ref(&input), &output).unwrap();

        fs::rename(&input, &displaced).unwrap();
        fs::write(&input, b"replacement-input").unwrap();
        let mut retained = validated.into_files().next().unwrap();
        let mut bytes = Vec::new();
        retained.read_to_end(&mut bytes).unwrap();

        assert_eq!(bytes, b"validated-input");
        fs::remove_file(input).unwrap();
        fs::remove_file(displaced).unwrap();
    }

    #[test]
    fn atomically_replaces_existing_destination() {
        let destination = test_path("replacement");
        fs::write(&destination, b"old-output").unwrap();

        write_bytes_atomically(&destination, b"new-output").unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new-output");
        assert_no_sibling_temporary(&destination);
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn replaces_a_destination_another_reader_still_holds_open() {
        let destination = test_path("replacement-held-open");
        fs::write(&destination, b"old-output").unwrap();
        let mut reader = open_delete_shared_reader(&destination);

        write_bytes_atomically(&destination, b"new-output").unwrap();

        // The reader keeps the revision it opened; the path shows the new one.
        let mut held = Vec::new();
        reader.read_to_end(&mut held).unwrap();
        assert_eq!(held, b"old-output");
        drop(reader);
        assert_eq!(fs::read(&destination).unwrap(), b"new-output");
        assert_no_sibling_temporary(&destination);
        fs::remove_file(destination).unwrap();
    }

    fn open_delete_shared_reader(path: &Path) -> File {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            const FILE_SHARE_WRITE: u32 = 2;
            const FILE_SHARE_DELETE: u32 = 4;
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        }
        options.open(path).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn atomically_replaces_existing_destination_with_its_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let destination = test_path("replacement-permissions");
        fs::write(&destination, b"old-output").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();

        write_bytes_atomically(&destination, b"new-output").unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new-output");
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_no_sibling_temporary(&destination);
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn publication_rejects_a_path_replacement_after_the_first_witness_check() {
        let destination = test_path("replacement-after-witness");
        let displaced = test_path("replacement-after-witness-displaced");
        fs::write(&destination, b"admitted-output").unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        output.file_mut().unwrap().write_all(b"app-output").unwrap();

        let result = output.publish_if_unchanged_after(|| {
            fs::rename(&destination, &displaced).unwrap();
            fs::write(&destination, b"external-output").unwrap();
        });

        assert!(result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"external-output");
        assert_eq!(fs::read(&displaced).unwrap(), b"admitted-output");
        fs::remove_file(destination).unwrap();
        fs::remove_file(displaced).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_a_symlink_destination_without_replacing_the_link() {
        use std::os::unix::fs::symlink;

        let destination = test_path("symlink-destination");
        let referent = test_path("symlink-referent");
        fs::write(&referent, b"referent-output").unwrap();
        symlink(&referent, &destination).unwrap();

        let result = AtomicOutput::create(&destination);

        assert!(result.is_err());
        assert!(fs::symlink_metadata(&destination)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&referent).unwrap(), b"referent-output");
        fs::remove_file(destination).unwrap();
        fs::remove_file(referent).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn witness_rejects_repointed_parent_symlink_when_held_inode_is_untouched() {
        use std::os::unix::fs::symlink;

        let root = test_path("witness-parent-symlink");
        let dir_a = root.join("dir-a");
        let dir_b = root.join("dir-b");
        let current = root.join("current");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(dir_a.join("doc.pdf"), b"revision-bytes").unwrap();
        fs::write(dir_b.join("doc.pdf"), b"revision-bytes").unwrap();
        symlink(&dir_a, &current).unwrap();

        let witness = PathRevisionWitness::capture(&current.join("doc.pdf")).unwrap();

        fs::remove_file(&current).unwrap();
        symlink(&dir_b, &current).unwrap();

        let error = witness.assert_current().unwrap_err();
        assert!(error.to_string().contains("Revision witness path changed"));

        fs::remove_file(&current).unwrap();
        fs::remove_file(dir_a.join("doc.pdf")).unwrap();
        fs::remove_file(dir_b.join("doc.pdf")).unwrap();
        fs::remove_dir(&dir_a).unwrap();
        fs::remove_dir(&dir_b).unwrap();
        fs::remove_dir(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_destination_ctime_only_permission_change() {
        let destination = test_path("ctime-only-change");
        fs::write(&destination, b"admitted-output").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o644)).unwrap();

        let mut output = AtomicOutput::create(&destination).unwrap();
        output.file_mut().unwrap().write_all(b"app-output").unwrap();

        let result = output.publish_if_unchanged_after(|| {
            fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();
        });

        assert!(result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"admitted-output");
        assert_no_sibling_temporary(&destination);
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn destination_snapshots_match_requires_every_field_to_agree() {
        use std::time::Duration;

        let baseline = || DestinationSnapshot {
            identity: Some(FileIdentity {
                volume: 7,
                index: 42,
            }),
            length: 128,
            modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            sample: b"baseline-sample".to_vec(),
            #[cfg(unix)]
            changed: (1_700_000_000, 500_000),
            #[cfg(unix)]
            mode: 0o100644,
        };

        let reference = baseline();
        assert!(destination_snapshots_match(&reference, &baseline()));

        let mut diff_identity = baseline();
        diff_identity.identity = Some(FileIdentity {
            volume: 7,
            index: 43,
        });
        assert!(!destination_snapshots_match(&reference, &diff_identity));

        let mut diff_length = baseline();
        diff_length.length = 129;
        assert!(!destination_snapshots_match(&reference, &diff_length));

        let mut diff_modified = baseline();
        diff_modified.modified = Some(UNIX_EPOCH + Duration::from_secs(1_700_000_001));
        assert!(!destination_snapshots_match(&reference, &diff_modified));

        let mut diff_sample = baseline();
        diff_sample.sample = b"mutated!-sample".to_vec();
        assert!(!destination_snapshots_match(&reference, &diff_sample));

        #[cfg(unix)]
        {
            let mut diff_changed = baseline();
            diff_changed.changed = (1_700_000_000, 500_001);
            assert!(!destination_snapshots_match(&reference, &diff_changed));

            let mut diff_mode = baseline();
            diff_mode.mode = 0o100600;
            assert!(!destination_snapshots_match(&reference, &diff_mode));
        }
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let path = test_path(label);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn file_identity_matches_windows_volume_and_file_index_across_handles_and_links() {
        use std::{
            ffi::c_void,
            os::windows::io::{AsRawHandle, RawHandle},
            ptr::null_mut,
        };

        #[repr(C)]
        struct IoStatusBlock {
            status_or_pointer: usize,
            information: usize,
        }

        #[link(name = "ntdll")]
        extern "system" {
            fn NtQueryInformationFile(
                file: RawHandle,
                status: *mut IoStatusBlock,
                info: *mut c_void,
                size: u32,
                class: u32,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetVolumeInformationByHandleW(
                file: RawHandle,
                name: *mut u16,
                name_len: u32,
                serial: *mut u32,
                max_component_len: *mut u32,
                flags: *mut u32,
                fs_name: *mut u16,
                fs_name_len: u32,
            ) -> i32;
        }

        let dir = TestDirectory::new("windows-file-id");
        let original = dir.0.join("original");
        let alias = dir.0.join("alias");
        let other = dir.0.join("other");
        fs::write(&original, b"same bytes").unwrap();
        fs::write(&other, b"same bytes").unwrap();
        fs::hard_link(&original, &alias).unwrap();
        let file = File::open(&original).unwrap();
        let identity = file_identity(&file).unwrap().unwrap();
        assert!(
            file_identity(&File::open(&original).unwrap())
                .unwrap()
                .as_ref()
                == Some(&identity)
        );
        assert!(file_identity(&File::open(alias).unwrap()).unwrap().as_ref() == Some(&identity));
        let other = file_identity(&File::open(other).unwrap()).unwrap().unwrap();
        assert_eq!(identity.volume, other.volume);
        assert_ne!(identity.index, other.index);

        // FileInternalInformation exposes the complete NTFS file index as one LARGE_INTEGER.
        const FILE_INTERNAL_INFORMATION: u32 = 6;
        let mut status = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let mut index = 0u64;
        let mut serial = 0;
        assert_eq!(
            unsafe {
                NtQueryInformationFile(
                    file.as_raw_handle(),
                    &mut status,
                    (&mut index as *mut u64).cast(),
                    std::mem::size_of::<u64>() as u32,
                    FILE_INTERNAL_INFORMATION,
                )
            },
            0
        );
        assert_ne!(
            unsafe {
                GetVolumeInformationByHandleW(
                    file.as_raw_handle(),
                    null_mut(),
                    0,
                    &mut serial,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    0,
                )
            },
            0,
            "{}",
            io::Error::last_os_error()
        );
        assert_eq!(identity.volume, u64::from(serial));
        assert_eq!(identity.index, index);
    }

    #[cfg(windows)]
    #[test]
    fn revision_witness_rejects_windows_edits_and_identical_replacements_with_pinned_mtime() {
        use std::{fs::FileTimes, time::Duration};

        let dir = TestDirectory::new("windows-witness");
        let path = dir.0.join("admitted");
        let replacement = dir.0.join("replacement");
        let stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let write_with_pinned_time = |path: &Path, bytes: &[u8]| {
            fs::write(path, bytes).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(FileTimes::new().set_modified(stamp))
                .unwrap();
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), stamp);
        };
        for (label, edited_bytes) in [
            ("content", Some(b"after!" as &[u8])),
            ("length", Some(b"before longer" as &[u8])),
            ("identity", None),
        ] {
            write_with_pinned_time(&path, b"before");
            let witness = PathRevisionWitness::capture(&path).unwrap();
            witness.assert_current().unwrap();
            if let Some(bytes) = edited_bytes {
                write_with_pinned_time(&path, bytes);
            } else {
                write_with_pinned_time(&replacement, b"before");
                fs::rename(&replacement, &path).unwrap();
            }
            assert_eq!(
                witness.assert_current().unwrap_err().to_string(),
                "Revision witness path changed",
                "{label}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn unsupported_windows_seed_leaves_a_writable_owned_stage_for_streaming() {
        let dir = TestDirectory::new("windows-seed-fallback");
        let source = dir.0.join("source");
        let destination = dir.0.join("destination");
        fs::write(&source, b"input").unwrap();
        let mut output = AtomicOutput::create(&destination).unwrap();
        assert!(!output
            .seed_from_path_after(&source, seed_file, || {}, || {})
            .unwrap());
        let stage = output.temporary_path().to_path_buf();
        assert_eq!(fs::read(&stage).unwrap(), b"");
        output.file_mut().unwrap().write_all(b"streamed").unwrap();
        drop(output);
        assert!(!stage.exists());
        assert!(!destination.exists());
        assert_eq!(fs::read(source).unwrap(), b"input");
    }

    #[test]
    fn witness_samples_first_middle_and_last_64kib_blocks_of_320kib_file() {
        const BLOCK: usize = 65_536;
        let path = test_path("witness-sampling-320kib");
        let mut contents = Vec::with_capacity(5 * BLOCK);
        for fill in [0x11u8, 0x22, 0x33, 0x44, 0x55] {
            contents.extend(std::iter::repeat_n(fill, BLOCK));
        }
        assert_eq!(contents.len(), 327_680);
        fs::write(&path, &contents).unwrap();

        let witness = PathRevisionWitness::capture(&path).unwrap();

        let mut expected = Vec::with_capacity(3 * BLOCK);
        expected.extend(std::iter::repeat_n(0x11u8, BLOCK));
        expected.extend(std::iter::repeat_n(0x33u8, BLOCK));
        expected.extend(std::iter::repeat_n(0x55u8, BLOCK));
        assert_eq!(witness.snapshot.sample.len(), 196_608);
        assert_eq!(witness.snapshot.sample, expected);

        drop(witness);
        fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    fn copy_stage_seeder(source: &Path, destination: &Path) -> io::Result<bool> {
        let permissions = fs::metadata(source)?.permissions();
        fs::copy(source, destination)?;
        fs::set_permissions(destination, permissions)?;
        Ok(true)
    }

    #[cfg(target_os = "macos")]
    fn temp_dir_supports_clonefile() -> bool {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};

        let probe_source = test_path("clonefile-capability-source");
        let probe_destination = test_path("clonefile-capability-destination");
        fs::write(&probe_source, b"probe").unwrap();
        let source_c = CString::new(probe_source.as_os_str().as_bytes()).unwrap();
        let destination_c = CString::new(probe_destination.as_os_str().as_bytes()).unwrap();
        let result = unsafe { libc::clonefile(source_c.as_ptr(), destination_c.as_ptr(), 0) };
        let error = io::Error::last_os_error();
        let _ = fs::remove_file(&probe_destination);
        let _ = fs::remove_file(&probe_source);
        if result == 0 {
            return true;
        }
        assert!(
            matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP)),
            "unexpected clonefile capability probe error: {error}"
        );
        false
    }

    #[cfg(unix)]
    #[test]
    fn seeding_rejects_same_length_symlink_before_changing_referent_permissions() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let source = test_path("seed-symlink-source");
        let destination = test_path("seed-symlink-destination");
        let victim = test_path("seed-symlink-victim");
        fs::write(&victim, b"victim-data").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o400)).unwrap();

        let target_len = victim.as_os_str().as_bytes().len();
        fs::write(&source, vec![b'x'; target_len]).unwrap();

        let mut output = AtomicOutput::create(&destination).unwrap();
        let temp_path = output.temporary_path().to_path_buf();

        let seeded = output
            .seed_from_path_after(
                &source,
                copy_stage_seeder,
                || {
                    fs::remove_file(&temp_path).unwrap();
                    symlink(&victim, &temp_path).unwrap();
                    assert_eq!(
                        fs::symlink_metadata(&temp_path).unwrap().len() as usize,
                        target_len
                    );
                },
                || {},
            )
            .unwrap();

        assert!(!seeded);
        assert_eq!(
            fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(output.file().unwrap().metadata().unwrap().len(), 0);
        assert!(fs::symlink_metadata(output.temporary_path())
            .unwrap()
            .file_type()
            .is_file());

        drop(output);
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(victim).unwrap();
        fs::remove_file(source).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn seeding_accepts_exact_length_and_falls_back_on_wrong_length_regular_stage() {
        let source = test_path("seed-length-source");
        let destination = test_path("seed-length-destination");
        fs::write(&source, b"exact-seed-bytes").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).unwrap();

        let mut exact_output = AtomicOutput::create(&destination).unwrap();
        let exact_seeded = exact_output
            .seed_from_path_after(&source, copy_stage_seeder, || {}, || {})
            .unwrap();
        assert!(exact_seeded);
        assert_eq!(
            fs::symlink_metadata(exact_output.temporary_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o600,
            0o600
        );
        exact_output
            .file_mut()
            .unwrap()
            .write_all(b"-appended")
            .unwrap();
        assert_eq!(
            fs::read(exact_output.temporary_path()).unwrap(),
            b"exact-seed-bytes-appended"
        );
        drop(exact_output);

        let mut unsupported_output = AtomicOutput::create(&destination).unwrap();
        let unsupported_seeded = unsupported_output
            .seed_from_path_after(&source, |_, _| Ok(false), || {}, || {})
            .unwrap();
        assert!(!unsupported_seeded);
        assert_eq!(
            unsupported_output.file().unwrap().metadata().unwrap().len(),
            0
        );
        unsupported_output
            .file_mut()
            .unwrap()
            .write_all(b"fallback")
            .unwrap();
        assert_eq!(
            fs::read(unsupported_output.temporary_path()).unwrap(),
            b"fallback"
        );
        drop(unsupported_output);

        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();

        let mut wrong_output = AtomicOutput::create(&destination).unwrap();
        let temp_path = wrong_output.temporary_path().to_path_buf();
        let wrong_seeded = wrong_output
            .seed_from_path_after(
                &source,
                copy_stage_seeder,
                || {
                    fs::write(&temp_path, b"short").unwrap();
                },
                || {},
            )
            .unwrap();

        assert!(!wrong_seeded);
        assert_eq!(wrong_output.file().unwrap().metadata().unwrap().len(), 0);
        assert_eq!(fs::read(wrong_output.temporary_path()).unwrap(), b"");

        drop(wrong_output);
        fs::remove_file(source).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn seeding_errors_when_regular_stage_is_truncated_before_restat() {
        let source = test_path("seed-truncate-source");
        let destination = test_path("seed-truncate-destination");
        fs::write(&source, b"seed-payload-bytes").unwrap();

        let mut output = AtomicOutput::create(&destination).unwrap();
        let temp_path = output.temporary_path().to_path_buf();

        let result = output.seed_from_path_after(
            &source,
            copy_stage_seeder,
            || {},
            || {
                fs::write(&temp_path, b"short").unwrap();
            },
        );

        let error = result.unwrap_err();
        assert!(error
            .to_string()
            .contains("Seeded output changed before it could be opened"));
        drop(output);
        assert_no_sibling_temporary(&destination);
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn publication_reports_disappeared_destination_and_cleans_temporary() {
        let dir = TestDirectory::new("disappeared-destination");
        let destination = dir.0.join("destination");
        let moved = dir.0.join("moved");
        fs::write(&destination, b"admitted-output").unwrap();
        let mut reader = open_delete_shared_reader(&destination);
        let mut output = AtomicOutput::create(&destination).unwrap();
        output.file_mut().unwrap().write_all(b"app-output").unwrap();

        let error = output
            .publish_if_unchanged_after(|| {
                fs::rename(&destination, &moved).unwrap();
            })
            .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("Destination disappeared"));
        assert!(!destination.exists());
        assert_no_sibling_temporary(&destination);
        let mut held = Vec::new();
        reader.read_to_end(&mut held).unwrap();
        assert_eq!(held, b"admitted-output");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_clone_seeds_readonly_source_into_writable_stage_and_falls_back_on_uncloneable_source()
    {
        let source = test_path("macos-readonly-clone-source");
        let destination = test_path("macos-readonly-clone-destination");
        fs::write(&source, b"readonly-source-bytes").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).unwrap();

        let clone_supported = temp_dir_supports_clonefile();
        let mut output = AtomicOutput::create(&destination).unwrap();
        let seeded = output.seed_from_path(&source).unwrap();
        if clone_supported {
            assert!(seeded);
            assert_eq!(
                fs::symlink_metadata(output.temporary_path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o600,
                0o600
            );
            output.file_mut().unwrap().write_all(b"-appended").unwrap();
            assert_eq!(
                fs::read(output.temporary_path()).unwrap(),
                b"readonly-source-bytes-appended"
            );
            assert_eq!(fs::read(&source).unwrap(), b"readonly-source-bytes");
        } else {
            assert!(!seeded);
            assert_eq!(output.file().unwrap().metadata().unwrap().len(), 0);
            output
                .file_mut()
                .unwrap()
                .write_all(b"non-cloneable-fallback")
                .unwrap();
            assert_eq!(
                fs::read(output.temporary_path()).unwrap(),
                b"non-cloneable-fallback"
            );
        }
        drop(output);

        // `/dev/null` lives on devfs and cannot be APFS-cloned, so `clonefile`
        // fails without creating a stage and `seed_from_path` must fall back.
        let mut fallback_output = AtomicOutput::create(&destination).unwrap();
        let fallback_seeded = fallback_output
            .seed_from_path(Path::new("/dev/null"))
            .unwrap();
        assert!(!fallback_seeded);
        fallback_output
            .file_mut()
            .unwrap()
            .write_all(b"streamed-fallback")
            .unwrap();
        assert_eq!(
            fs::read(fallback_output.temporary_path()).unwrap(),
            b"streamed-fallback"
        );
        drop(fallback_output);

        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn publication_preserves_substituted_stage_when_destination_validation_fails() {
        let dir = TestDirectory::new("substituted-stage-dest-failed");
        let destination = dir.0.join("destination");
        let displaced = dir.0.join("displaced");
        let replacement_source = dir.0.join("foreign");
        fs::write(&destination, b"existing-destination").unwrap();

        let mut output = AtomicOutput::create(&destination).unwrap();
        let temporary_path = output.temporary_path().to_path_buf();
        output
            .file_mut()
            .unwrap()
            .write_all(b"staged-output-12")
            .unwrap();

        fs::write(&replacement_source, b"foreign-entry-12").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&replacement_source, fs::Permissions::from_mode(0o640)).unwrap();

        let error = output
            .publish_if_unchanged_after(|| {
                fs::rename(&destination, &displaced).unwrap();
                fs::rename(&replacement_source, &temporary_path).unwrap();
            })
            .unwrap_err();

        assert!(error.to_string().contains("Destination disappeared"));
        assert!(!destination.exists());
        assert_eq!(fs::read(&temporary_path).unwrap(), b"foreign-entry-12");
        #[cfg(unix)]
        assert_eq!(
            fs::symlink_metadata(&temporary_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        // Also verify dropping without calling `publish` preserves a substituted stage.
        fs::write(&destination, b"existing-destination").unwrap();
        let mut dropped_output = AtomicOutput::create(&destination).unwrap();
        let dropped_temp = dropped_output.temporary_path().to_path_buf();
        dropped_output
            .file_mut()
            .unwrap()
            .write_all(b"staged-output-12")
            .unwrap();
        fs::write(&replacement_source, b"dropped-foreign-12").unwrap();
        fs::rename(&replacement_source, &dropped_temp).unwrap();

        drop(dropped_output);

        assert_eq!(fs::read(&destination).unwrap(), b"existing-destination");
        assert_eq!(fs::read(&dropped_temp).unwrap(), b"dropped-foreign-12");
    }

    #[test]
    fn publication_rejects_substituted_same_size_stage_and_leaves_it_intact() {
        let dir = TestDirectory::new("substituted-stage");
        let destination = dir.0.join("destination");
        let replacement_source = dir.0.join("foreign");
        fs::write(&destination, b"existing-destination").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();

        let mut output = AtomicOutput::create(&destination).unwrap();
        let temporary_path = output.temporary_path().to_path_buf();
        output
            .file_mut()
            .unwrap()
            .write_all(b"staged-output-12")
            .unwrap();

        fs::write(&replacement_source, b"foreign-entry-12").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&replacement_source, fs::Permissions::from_mode(0o640)).unwrap();

        let result = output.publish_if_unchanged_after(|| {
            fs::rename(&replacement_source, &temporary_path).unwrap();
        });

        assert_eq!(
            result.unwrap_err().to_string(),
            "Temporary output identity changed before publication"
        );
        assert_eq!(fs::read(&destination).unwrap(), b"existing-destination");
        assert_eq!(fs::read(&temporary_path).unwrap(), b"foreign-entry-12");
        #[cfg(unix)]
        assert_eq!(
            fs::symlink_metadata(&temporary_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        // Also verify swapping before `publish` leaves substitute permissions untouched
        // because destination permissions are applied through the open stage descriptor.
        let mut early_output = AtomicOutput::create(&destination).unwrap();
        let early_temp = early_output.temporary_path().to_path_buf();
        early_output
            .file_mut()
            .unwrap()
            .write_all(b"staged-output-12")
            .unwrap();
        fs::write(&replacement_source, b"early-foreign-12").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&replacement_source, fs::Permissions::from_mode(0o640)).unwrap();
        fs::rename(&replacement_source, &early_temp).unwrap();

        assert_eq!(
            early_output.publish_if_unchanged().unwrap_err().to_string(),
            "Temporary output identity changed before publication"
        );
        assert_eq!(fs::read(&destination).unwrap(), b"existing-destination");
        assert_eq!(fs::read(&early_temp).unwrap(), b"early-foreign-12");
        #[cfg(unix)]
        assert_eq!(
            fs::symlink_metadata(&early_temp)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    fn test_path(label: &str) -> PathBuf {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "evb-native-support-{label}-{}-{sequence}",
            process::id()
        ))
    }

    fn assert_no_sibling_temporary(destination: &Path) {
        let parent = destination.parent().unwrap();
        let marker = format!(
            ".{}.evb-tmp-",
            destination.file_name().unwrap().to_string_lossy()
        );
        let leftovers = fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&marker))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "temporary output was not cleaned");
    }
}
