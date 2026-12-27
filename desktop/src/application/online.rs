//! Non-hydrating detection of cloud files whose contents are stored only online
//! (iCloud Drive / FileProvider dataless files on macOS; OneDrive / Cloud Files
//! placeholders on Windows) and classification of OS errors returned when a
//! cloud provider cannot download them.
use crate::store::reach;
use std::{io, path::Path};

#[cfg(any(target_os = "macos", windows))]
use std::fs;

/// macOS APFS / FileProvider flag in `stat.st_flags` (`<sys/stat.h>`): the
/// directory entry exists locally, while the file's data is stored only online.
pub(crate) const SF_DATALESS: u32 = 0x4000_0000;

#[cfg(any(windows, test))]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
};

/// Whether a macOS `stat.st_flags` bitmask marks a dataless (online-only) file.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const fn is_macos_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// An unpinned but hydrated file is still available locally.
#[cfg(any(windows, test))]
fn is_windows_online_only(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

/// Keep the OS constants in one place. A cloud-filter error can describe a
/// lock or permissions even when the file is already available locally.
#[cfg(any(windows, test))]
fn windows_cloud_code(code: i32) -> Option<&'static str> {
    use windows_sys::Win32::Foundation::{
        ERROR_CLOUD_FILE_ACCESS_DENIED, ERROR_CLOUD_FILE_AUTHENTICATION_FAILED,
        ERROR_CLOUD_FILE_IN_USE, ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE,
        ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT, ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING,
        ERROR_CLOUD_FILE_PROVIDER_TERMINATED, ERROR_CLOUD_FILE_READ_ONLY_VOLUME,
        ERROR_CLOUD_FILE_REQUEST_TIMEOUT, ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT, ERROR_FILE_OFFLINE,
    };
    match u32::try_from(code).ok()? {
        ERROR_FILE_OFFLINE
        | ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING
        | ERROR_CLOUD_FILE_AUTHENTICATION_FAILED
        | ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
        | ERROR_CLOUD_FILE_PROVIDER_TERMINATED
        | ERROR_CLOUD_FILE_REQUEST_TIMEOUT
        | ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT => Some("online-only"),
        ERROR_CLOUD_FILE_IN_USE | ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT => Some("file-busy"),
        ERROR_CLOUD_FILE_READ_ONLY_VOLUME | ERROR_CLOUD_FILE_ACCESS_DENIED => {
            Some("permission-denied")
        }
        _ => None,
    }
}

#[cfg(not(any(windows, test)))]
fn windows_cloud_code(_: i32) -> Option<&'static str> {
    None
}

fn is_windows_cloud_error(code: i32) -> bool {
    windows_cloud_code(code) == Some("online-only")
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

// A placeholder flag describes the file, not why an operation failed.
// Only use it to disambiguate a transport failure.
fn transport_failure(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::*;
    matches!(
        kind,
        TimedOut
            | NetworkDown
            | NetworkUnreachable
            | HostUnreachable
            | ConnectionAborted
            | ConnectionReset
            | NotConnected
    )
}

pub(crate) fn cloud_io_code(error: &io::Error) -> Option<&'static str> {
    if cfg!(windows) {
        windows_cloud_code(error.raw_os_error()?)
    } else {
        None
    }
}

/// Whether `message` from an external process carries a platform cloud-provider
/// recall error code.
pub(crate) fn is_cloud_error_message(message: &str) -> bool {
    cfg!(windows) && is_windows_cloud_error_message(message)
}

/// Checks whether `path` is marked online-only directly on the current thread without opening or
/// downloading it. For callers already running inside a bounded `reach` probe thread.
pub(crate) fn is_online_only_direct(path: &Path) -> bool {
    #[cfg(test)]
    if test_marked_online(path) {
        return true;
    }
    metadata_online_only(path)
}

/// Queries file metadata without opening or downloading `path`, returning `true`
/// when the filesystem marks the file as online-only.
pub(crate) fn is_online_only(path: &Path) -> bool {
    #[cfg(test)]
    if test_marked_online(path) {
        return true;
    }
    // A transport failure can mean that its drive answers nothing at all, not even this.
    let asked = path.to_owned();
    cfg!(any(target_os = "macos", windows))
        && reach::within(path, reach::BRIEF, move || metadata_online_only(&asked)) == Some(true)
}

/// Whether failing a direct OS operation on `path` with `error` was caused by
/// an online-only cloud file that could not be downloaded. Definite storage,
/// read-only, permission, busy, and non-recall errors are never rewritten.
pub(crate) fn is_online_only_failure(path: &Path, error: &io::Error) -> bool {
    cloud_io_code(error) == Some("online-only")
        || (transport_failure(error.kind()) && is_online_only(path))
}

/// Child processes retain the OS error number in their diagnostic.
pub(crate) fn is_online_only_engine_error(path: &Path, code: &str, message: &str) -> bool {
    matches!(code, "io" | "open" | "native-failure")
        && os_error_code(message)
            .is_some_and(|n| is_online_only_failure(path, &io::Error::from_raw_os_error(n)))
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
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_UNPINNED,
        };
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
    fn provider_stopped_is_recall() {
        assert!(is_windows_cloud_error(362));
        assert!(is_windows_cloud_error_message(
            "Provider not running (os error 362)"
        ));
    }

    #[test]
    fn corrupt_cloud_metadata_is_not_recall() {
        assert!(!is_windows_cloud_error(363));
        assert!(!is_windows_cloud_error_message(
            "Corrupt metadata (os error 363)"
        ));
    }

    #[test]
    fn windows_cloud_errors_and_messages_are_distinguished_from_local_errors() {
        assert!(is_windows_cloud_error(4350)); // ERROR_FILE_OFFLINE
        assert!(is_windows_cloud_error(386)); // ERROR_CLOUD_FILE_AUTHENTICATION_FAILED
        assert!(is_windows_cloud_error(388)); // ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE
        assert!(is_windows_cloud_error(404)); // ERROR_CLOUD_FILE_PROVIDER_TERMINATED
        assert!(is_windows_cloud_error(426)); // ERROR_CLOUD_FILE_REQUEST_TIMEOUT
        assert!(is_windows_cloud_error(475)); // ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT
        assert_eq!(windows_cloud_code(391), Some("file-busy")); // ERROR_CLOUD_FILE_IN_USE
        assert_eq!(windows_cloud_code(397), Some("file-busy")); // ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT
        assert_eq!(windows_cloud_code(381), Some("permission-denied")); // ERROR_CLOUD_FILE_READ_ONLY_VOLUME
        assert_eq!(windows_cloud_code(395), Some("permission-denied")); // ERROR_CLOUD_FILE_ACCESS_DENIED
        assert!(!is_windows_cloud_error(2)); // ERROR_FILE_NOT_FOUND
        assert!(!is_windows_cloud_error(5)); // ERROR_ACCESS_DENIED
        assert!(!is_windows_cloud_error(32)); // ERROR_SHARING_VIOLATION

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
