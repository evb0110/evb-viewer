//! Non-hydrating detection of cloud files whose contents are stored only online
//! (iCloud Drive / FileProvider dataless files on macOS; OneDrive / Cloud Files
//! placeholders on Windows) and classification of OS errors returned when a
//! cloud provider cannot download them.
use std::{io, path::Path};

#[cfg(any(target_os = "macos", windows))]
use std::fs;

/// macOS APFS / FileProvider flag in `stat.st_flags` (`<sys/stat.h>`): the
/// directory entry exists locally, while the file's data is stored only online.
pub(crate) const SF_DATALESS: u32 = 0x4000_0000;

/// Windows file attributes (`Win32::Storage::FileSystem`) indicating that the
/// file's data is not stored locally and opening or reading it recalls from
/// remote/cloud storage. `FILE_ATTRIBUTE_UNPINNED` (`0x0010_0000`) alone is
/// intentionally excluded because a hydrated file that the provider may later
/// evict still has its data on disk.
pub(crate) const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
pub(crate) const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub(crate) const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

const WINDOWS_ONLINE_ONLY_MASK: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

/// Whether a macOS `stat.st_flags` bitmask marks a dataless (online-only) file.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const fn is_macos_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// Whether Windows file attributes mark a file whose contents are online-only.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn is_windows_online_only(attributes: u32) -> bool {
    attributes & WINDOWS_ONLINE_ONLY_MASK != 0
}

/// Whether a Win32 error code (`ERROR_FILE_OFFLINE` or `ERROR_CLOUD_FILE_*`)
/// positively reports that an online-only cloud file could not be recalled
/// because the provider is offline, stopped, unauthenticated, or timed out.
pub(crate) const fn is_windows_cloud_error(code: i32) -> bool {
    matches!(
        code,
        4350 // ERROR_FILE_OFFLINE
            | 363 // ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING
            | 386 // ERROR_CLOUD_FILE_AUTHENTICATION_FAILED
            | 388 // ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
            | 404 // ERROR_CLOUD_FILE_PROVIDER_TERMINATED
            | 426 // ERROR_CLOUD_FILE_REQUEST_TIMEOUT
            | 475 // ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT
    )
}

/// Whether a Win32 cloud-filter error reports a file or property lock rather
/// than an offline placeholder recall failure.
pub(crate) const fn is_windows_cloud_busy_error(code: i32) -> bool {
    matches!(
        code,
        391 // ERROR_CLOUD_FILE_IN_USE
            | 397 // ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT
    )
}

/// Whether a Win32 cloud-filter error reports permissions or a read-only
/// volume rather than an offline placeholder recall failure.
pub(crate) const fn is_windows_cloud_permission_error(code: i32) -> bool {
    matches!(
        code,
        381 // ERROR_CLOUD_FILE_READ_ONLY_VOLUME
            | 395 // ERROR_CLOUD_FILE_ACCESS_DENIED
    )
}

fn os_error_code(message: &str) -> Option<i32> {
    message
        .rsplit_once("(os error ")
        .and_then(|(_, number)| number.split_once(')')?.0.parse().ok())
}

/// Whether an OS error text from a child process ends in a Windows cloud recall
/// error code `(os error N)`.
pub(crate) fn is_windows_cloud_error_message(message: &str) -> bool {
    os_error_code(message).is_some_and(is_windows_cloud_error)
}

/// Whether a Unix `(os error N)` suffix from a child process matches a cloud
/// recall / network / I/O failure rather than a local permission, read-only,
/// space, or missing-file error.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn is_unix_recall_error_message(message: &str) -> bool {
    let Some(code) = os_error_code(message) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        matches!(
            code,
            5 // EIO
                | 6 // ENXIO
                | 50 // ENETDOWN
                | 51 // ENETUNREACH
                | 53 // ECONNABORTED
                | 54 // ECONNRESET
                | 60 // ETIMEDOUT
                | 64 // EHOSTDOWN
                | 65 // EHOSTUNREACH
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        matches!(
            code,
            5 // EIO
                | 6 // ENXIO
                | 100 // ENETDOWN
                | 101 // ENETUNREACH
                | 103 // ECONNABORTED
                | 104 // ECONNRESET
                | 110 // ETIMEDOUT
                | 112 // EHOSTDOWN
                | 113 // EHOSTUNREACH
        )
    }
}

/// Whether `error` carries a platform cloud-provider recall I/O failure code.
pub(crate) fn is_cloud_io_error(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error().is_some_and(is_windows_cloud_error)
}

/// Whether `error` carries a Windows cloud-filter busy/lock code.
pub(crate) fn is_cloud_busy_io_error(error: &io::Error) -> bool {
    cfg!(windows)
        && error
            .raw_os_error()
            .is_some_and(is_windows_cloud_busy_error)
}

/// Whether `error` carries a Windows cloud-filter permission/read-only code.
pub(crate) fn is_cloud_permission_io_error(error: &io::Error) -> bool {
    cfg!(windows)
        && error
            .raw_os_error()
            .is_some_and(is_windows_cloud_permission_error)
}

/// Whether `message` from an external process carries a platform cloud-provider
/// recall error code.
pub(crate) fn is_cloud_error_message(message: &str) -> bool {
    cfg!(windows) && is_windows_cloud_error_message(message)
}

fn is_definite_local_io_error(error: &io::Error) -> bool {
    use io::ErrorKind::*;
    if matches!(
        error.kind(),
        StorageFull
            | QuotaExceeded
            | ReadOnlyFilesystem
            | ResourceBusy
            | ExecutableFileBusy
            | WouldBlock
            | Interrupted
            | AlreadyExists
    ) {
        return true;
    }
    #[cfg(windows)]
    if let Some(code) = error.raw_os_error()
        && matches!(
            code,
            32 | 33
                | 39
                | 112
                | 1295
                | 381
                | 387
                | 390
                | 391
                | 392
                | 393
                | 395
                | 396
                | 397
                | 398
                | 434
        )
    {
        return true;
    }
    false
}

/// Queries file metadata without opening or downloading `path`, returning `true`
/// when the filesystem marks the file as online-only.
pub(crate) fn is_online_only(path: &Path) -> bool {
    #[cfg(test)]
    if test_marked_online(path) {
        return true;
    }
    metadata_online_only(path)
}

/// Whether failing a direct OS operation on `path` with `error` was caused by
/// an online-only cloud file that could not be downloaded. Definite storage,
/// read-only, permission, busy, and non-recall errors are never rewritten.
pub(crate) fn is_online_only_failure(path: &Path, error: &io::Error) -> bool {
    if is_cloud_io_error(error) {
        return true;
    }
    if is_definite_local_io_error(error) || error.kind() == io::ErrorKind::PermissionDenied {
        return false;
    }
    is_online_only(path)
}

/// Whether a child-engine error positively identifies an online-only cloud
/// recall failure for `path`, without letting placeholder attributes override
/// unrelated scratch, permission, disk-full, or format failures.
pub(crate) fn is_online_only_engine_error(path: &Path, code: &str, message: &str) -> bool {
    if is_cloud_error_message(message) {
        return true;
    }
    #[cfg(unix)]
    if matches!(code, "io" | "open")
        && is_online_only(path)
        && is_unix_recall_error_message(message)
    {
        return true;
    }
    let _ = (path, code);
    false
}

#[cfg(target_os = "macos")]
fn metadata_online_only(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_macos_dataless(meta.st_flags()) {
        return true;
    }
    if meta.file_type().is_symlink() {
        return fs::metadata(path).is_ok_and(|target| is_macos_dataless(target.st_flags()));
    }
    false
}

#[cfg(windows)]
fn metadata_online_only(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_windows_online_only(meta.file_attributes()) {
        return true;
    }
    if meta.file_type().is_symlink() {
        return fs::metadata(path)
            .is_ok_and(|target| is_windows_online_only(target.file_attributes()));
    }
    false
}

#[cfg(not(any(target_os = "macos", windows)))]
fn metadata_online_only(_path: &Path) -> bool {
    false
}

#[cfg(test)]
static TEST_ONLINE_PATHS: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn test_marked_online(path: &Path) -> bool {
    TEST_ONLINE_PATHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|marked| marked == path)
}

#[cfg(test)]
pub(crate) struct FakeOnline(std::path::PathBuf);

#[cfg(test)]
impl FakeOnline {
    pub(crate) fn mark(path: &Path) -> Self {
        let path = path.to_path_buf();
        TEST_ONLINE_PATHS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.clone());
        Self(path)
    }
}

#[cfg(test)]
impl Drop for FakeOnline {
    fn drop(&mut self) {
        let mut paths = TEST_ONLINE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = paths.iter().position(|p| p == &self.0) {
            paths.remove(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_dataless_flag_matches_only_sf_dataless() {
        assert!(is_macos_dataless(SF_DATALESS));
        assert!(is_macos_dataless(SF_DATALESS | 0x0000_0002));
        assert!(!is_macos_dataless(0));
        assert!(!is_macos_dataless(0x0000_0002)); // UF_IMMUTABLE
    }

    #[test]
    fn windows_online_only_attributes_match_placeholders_not_hydrated_unpinned() {
        const FILE_ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;
        assert!(is_windows_online_only(FILE_ATTRIBUTE_OFFLINE));
        assert!(is_windows_online_only(FILE_ATTRIBUTE_RECALL_ON_OPEN));
        assert!(is_windows_online_only(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS));
        assert!(is_windows_online_only(
            FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_UNPINNED | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        ));
        assert!(!is_windows_online_only(FILE_ATTRIBUTE_ARCHIVE));
        assert!(!is_windows_online_only(
            FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_UNPINNED
        ));
    }

    #[test]
    fn windows_cloud_errors_and_messages_are_distinguished_from_local_errors() {
        assert!(is_windows_cloud_error(4350)); // ERROR_FILE_OFFLINE
        assert!(is_windows_cloud_error(363)); // ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING
        assert!(is_windows_cloud_error(386)); // ERROR_CLOUD_FILE_AUTHENTICATION_FAILED
        assert!(is_windows_cloud_error(388)); // ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
        assert!(is_windows_cloud_error(404)); // ERROR_CLOUD_FILE_PROVIDER_TERMINATED
        assert!(is_windows_cloud_error(426)); // ERROR_CLOUD_FILE_REQUEST_TIMEOUT
        assert!(is_windows_cloud_error(475)); // ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT
        assert!(is_windows_cloud_busy_error(391)); // ERROR_CLOUD_FILE_IN_USE
        assert!(is_windows_cloud_busy_error(397)); // ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT
        assert!(is_windows_cloud_permission_error(381)); // ERROR_CLOUD_FILE_READ_ONLY_VOLUME
        assert!(is_windows_cloud_permission_error(395)); // ERROR_CLOUD_FILE_ACCESS_DENIED
        assert!(!is_windows_cloud_error(2)); // ERROR_FILE_NOT_FOUND
        assert!(!is_windows_cloud_error(5)); // ERROR_ACCESS_DENIED
        assert!(!is_windows_cloud_error(32)); // ERROR_SHARING_VIOLATION

        assert!(is_windows_cloud_error_message(
            "failed to read PDF: The cloud file provider is not running. (os error 363)"
        ));
        assert!(is_windows_cloud_error_message(
            "The file is currently not available for use on this computer. (os error 4350)"
        ));
        assert!(!is_windows_cloud_error_message(
            "Access is denied. (os error 5)"
        ));
        assert!(!is_windows_cloud_error_message(
            "No space left on device (os error 28)"
        ));
    }

    #[test]
    fn local_regular_file_is_not_reported_as_online_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        assert!(!is_online_only(&path));
        {
            let _fake = FakeOnline::mark(&path);
            assert!(is_online_only(&path));
        }
        assert!(!is_online_only(&path));
    }

    #[test]
    fn non_recall_windows_cloud_codes_are_not_classified_as_online_only() {
        for code in [
            381, // ERROR_CLOUD_FILE_READ_ONLY_VOLUME
            387, // ERROR_CLOUD_FILE_INSUFFICIENT_RESOURCES
            390, // ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT
            391, // ERROR_CLOUD_FILE_IN_USE
            392, // ERROR_CLOUD_FILE_PINNED
            393, // ERROR_CLOUD_FILE_REQUEST_ABORTED
            395, // ERROR_CLOUD_FILE_ACCESS_DENIED
            396, // ERROR_CLOUD_FILE_INCOMPATIBLE_HARDLINKS
            397, // ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT
            398, // ERROR_CLOUD_FILE_REQUEST_CANCELED
            434, // ERROR_CLOUD_FILE_DEHYDRATION_DISALLOWED
        ] {
            assert!(
                !is_windows_cloud_error(code),
                "Win32 cloud code {code} must not be classified as an offline recall failure"
            );
        }
    }
}
