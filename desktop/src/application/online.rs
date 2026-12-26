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
/// reports that an online-only cloud file could not be recalled or accessed.
pub(crate) const fn is_windows_cloud_error(code: i32) -> bool {
    matches!(
        code,
        4350 // ERROR_FILE_OFFLINE
            | 358 // ERROR_CLOUD_FILE_PROPERTY_BLOB_CHECKSUM_MISMATCH
            | 362 // ERROR_CLOUD_FILE_SYNC_ROOT_METADATA_CORRUPT
            | 363 // ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING
            | 364 // ERROR_CLOUD_FILE_METADATA_CORRUPT
            | 365 // ERROR_CLOUD_FILE_METADATA_TOO_LARGE
            | 366 // ERROR_CLOUD_FILE_PROPERTY_BLOB_TOO_LARGE
            | 374 // ERROR_CLOUD_FILE_TOO_MANY_PROPERTY_BLOBS
            | 375 // ERROR_CLOUD_FILE_PROPERTY_VERSION_NOT_SUPPORTED
            | 377 // ERROR_CLOUD_FILE_NOT_IN_SYNC
            | 378 // ERROR_CLOUD_FILE_ALREADY_CONNECTED
            | 379 // ERROR_CLOUD_FILE_NOT_SUPPORTED
            | 380 // ERROR_CLOUD_FILE_INVALID_REQUEST
            | 381 // ERROR_CLOUD_FILE_READ_ONLY_VOLUME
            | 382 // ERROR_CLOUD_FILE_CONNECTED_PROVIDER_ONLY
            | 383 // ERROR_CLOUD_FILE_VALIDATION_FAILED
            | 386 // ERROR_CLOUD_FILE_AUTHENTICATION_FAILED
            | 387 // ERROR_CLOUD_FILE_INSUFFICIENT_RESOURCES
            | 388 // ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
            | 389 // ERROR_CLOUD_FILE_UNSUCCESSFUL
            | 390 // ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT
            | 391 // ERROR_CLOUD_FILE_IN_USE
            | 392 // ERROR_CLOUD_FILE_PINNED
            | 393 // ERROR_CLOUD_FILE_REQUEST_ABORTED
            | 394 // ERROR_CLOUD_FILE_PROPERTY_CORRUPT
            | 395 // ERROR_CLOUD_FILE_ACCESS_DENIED
            | 396 // ERROR_CLOUD_FILE_INCOMPATIBLE_HARDLINKS
            | 397 // ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT
            | 398 // ERROR_CLOUD_FILE_REQUEST_CANCELED
            | 404 // ERROR_CLOUD_FILE_PROVIDER_TERMINATED
            | 426 // ERROR_CLOUD_FILE_REQUEST_TIMEOUT
            | 434 // ERROR_CLOUD_FILE_DEHYDRATION_DISALLOWED
            | 475 // ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT
    )
}

/// Whether an OS error text from a child process ends in a Windows cloud error
/// code `(os error N)`.
pub(crate) fn is_windows_cloud_error_message(message: &str) -> bool {
    message
        .rsplit_once("(os error ")
        .and_then(|(_, number)| number.split_once(')')?.0.parse().ok())
        .is_some_and(is_windows_cloud_error)
}

/// Whether `error` carries a platform cloud-provider I/O failure code.
pub(crate) fn is_cloud_io_error(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error().is_some_and(is_windows_cloud_error)
}

/// Whether `message` from an external process carries a platform cloud-provider
/// error code.
pub(crate) fn is_cloud_error_message(message: &str) -> bool {
    cfg!(windows) && is_windows_cloud_error_message(message)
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

/// Whether failing to access `path` with `error` was caused by an online-only
/// cloud file that could not be downloaded.
pub(crate) fn is_online_only_failure(path: &Path, error: &io::Error) -> bool {
    is_cloud_io_error(error) || is_online_only(path)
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
        assert!(is_windows_cloud_error(388)); // ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
        assert!(is_windows_cloud_error(395)); // ERROR_CLOUD_FILE_ACCESS_DENIED
        assert!(is_windows_cloud_error(426)); // ERROR_CLOUD_FILE_REQUEST_TIMEOUT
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
}
