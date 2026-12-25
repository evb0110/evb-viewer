//! Atomic exchange of two bundles on one volume, and durable small writes.

use std::ffi::{CString, c_char, c_int, c_uint};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::{Error, Reason};

unsafe extern "C" {
    // <stdio.h>, macOS 10.12+. APFS and HFS+ support RENAME_SWAP.
    fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    // <unistd.h>
    fn access(path: *const c_char, mode: c_int) -> c_int;
}

const W_OK: c_int = 1 << 1;

const RENAME_SWAP: c_uint = 0x0000_0002;

// <sys/errno.h> on Darwin.
const EPERM: i32 = 1;
const EACCES: i32 = 13;
const EXDEV: i32 = 18;
const EINVAL: i32 = 22;
const ENOSPC: i32 = 28;
const EROFS: i32 = 30;
const ENOTSUP: i32 = 45;

/// Exchanges the directory entries `left` and `right` in one step: either
/// both moved or neither did, whatever interrupts the process.
pub(crate) fn exchange(left: &Path, right: &Path) -> Result<(), Error> {
    let to_c = |path: &Path| {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::new(Reason::Invalid, "path contains NUL"))
    };
    let (from, to) = (to_c(left)?, to_c(right)?);
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_SWAP) } != 0 {
        let error = io::Error::last_os_error();
        return Err(Error::new(
            classify(&error),
            format!(
                "exchanging {} and {}: {error}",
                left.display(),
                right.display()
            ),
        ));
    }
    Ok(())
}

/// A failure here is after the swap. Keep the journal and both copies.
pub(crate) fn sync_exchange(left: &Path, right: &Path) -> Result<(), Error> {
    for parent in [left.parent(), right.parent()].into_iter().flatten() {
        sync_dir(parent).map_err(|error| Error::io("syncing after the exchange", error))?;
    }
    Ok(())
}

/// Whether this user may change the directory entry `path` (its parent for a
/// rename, the directory itself for moving it to another parent). Checked
/// before the app quits; the exchange reports the same errors.
pub(crate) fn check_writable(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: a NUL-terminated string that outlives the call.
    if unsafe { access(path.as_ptr(), W_OK) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// What a failed exchange means for the user. None of these is retried with
/// elevation or a non-atomic fallback.
pub(crate) fn classify(error: &io::Error) -> Reason {
    match error.raw_os_error() {
        Some(EROFS) => Reason::ReadOnly,
        Some(EACCES | EPERM) => Reason::NeedsAuthorization,
        Some(EXDEV) => Reason::CrossVolume,
        Some(ENOTSUP | EINVAL) => Reason::SwapUnsupported,
        Some(ENOSPC) => Reason::NoSpace,
        _ => Reason::Io,
    }
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    crate::sync_file(&File::open(dir)?)
}

/// Writes `bytes` to a synced sibling temporary file and renames it over
/// `path`, so a reader sees the old or the new content, never a mix.
pub(crate) fn write_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("no parent directory"))?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = Path::new(&temporary);
    {
        match fs::remove_file(temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = File::create_new(temporary)?;
        file.write_all(bytes)?;
        crate::sync_file(&file)?;
    }
    fs::rename(temporary, path)?;
    sync_dir(parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_swaps_directory_trees_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (
            dir.path().join("left.app"),
            dir.path().join("sub/right.app"),
        );
        fs::create_dir_all(left.join("Contents")).unwrap();
        fs::create_dir_all(right.join("Contents")).unwrap();
        fs::write(left.join("Contents/id"), "left").unwrap();
        fs::write(right.join("Contents/id"), "right").unwrap();
        exchange(&left, &right).unwrap();
        assert_eq!(
            fs::read_to_string(left.join("Contents/id")).unwrap(),
            "right"
        );
        assert_eq!(
            fs::read_to_string(right.join("Contents/id")).unwrap(),
            "left"
        );
        let missing = exchange(&left, &dir.path().join("missing.app")).unwrap_err();
        assert_eq!(missing.reason, Reason::Io);
        assert_eq!(
            fs::read_to_string(left.join("Contents/id")).unwrap(),
            "right"
        );
    }

    #[test]
    fn errors_map_to_user_facing_reasons() {
        let reason = |code| classify(&io::Error::from_raw_os_error(code));
        assert_eq!(reason(EROFS), Reason::ReadOnly);
        assert_eq!(reason(EACCES), Reason::NeedsAuthorization);
        assert_eq!(reason(EPERM), Reason::NeedsAuthorization);
        assert_eq!(reason(EXDEV), Reason::CrossVolume);
        assert_eq!(reason(ENOTSUP), Reason::SwapUnsupported);
        assert_eq!(reason(ENOSPC), Reason::NoSpace);
        assert_eq!(reason(2), Reason::Io);
    }
}
