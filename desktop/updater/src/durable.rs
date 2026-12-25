//! Writes that must be on the disk before the next step.

use std::fs::File;
use std::io;

/// Brings the bytes of an open file or folder to the disk.
pub fn sync_file(file: &File) -> io::Result<()> {
    sync_file_with(file, File::sync_all)
}

/// `sync_file` with a replaceable first request. macOS asks the drive itself, which some network shares do not
/// support. The plain `fsync` is all they offer, and what Node falls back to. Every other error stays one.
pub fn sync_file_with(file: &File, full: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
    match full(file) {
        #[cfg(unix)]
        Err(error) if is_unsupported(&error) => plain_sync(file),
        result => result,
    }
}

#[cfg(unix)]
fn is_unsupported(error: &io::Error) -> bool {
    const EINVAL: i32 = 22;
    const ENOTTY: i32 = 25;
    const ENOTSUP: i32 = if cfg!(target_vendor = "apple") {
        45
    } else {
        95
    };
    matches!(error.raw_os_error(), Some(EINVAL | ENOTTY | ENOTSUP))
}

#[cfg(unix)]
fn plain_sync(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        // <unistd.h>
        fn fsync(file: std::ffi::c_int) -> std::ffi::c_int;
    }
    loop {
        // SAFETY: the descriptor stays open for the call.
        if unsafe { fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_a_request_the_volume_does_not_support_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = File::create(dir.path().join("file")).unwrap();
        let folder = File::open(dir.path()).unwrap();
        let unsupported = if cfg!(target_vendor = "apple") {
            45
        } else {
            95
        };
        for code in [unsupported, 22, 25] {
            for open in [&file, &folder] {
                sync_file_with(open, |_| Err(io::Error::from_raw_os_error(code))).unwrap();
            }
        }
        // EIO, ENOSPC, EBADF and EDQUOT on macOS and Linux.
        for code in [5, 28, 9, 69, 122] {
            let result = sync_file_with(&file, |_| Err(io::Error::from_raw_os_error(code)));
            assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
        }
    }
}
