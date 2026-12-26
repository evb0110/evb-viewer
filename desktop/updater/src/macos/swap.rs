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
    fn getattrlist(
        path: *const c_char,
        asked: *const AttributeList,
        answer: *mut VolumeAnswer,
        size: usize,
        options: c_uint,
    ) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn geteuid() -> c_uint;
}

/// `struct attrlist` of <sys/attr.h>.
#[repr(C)]
#[derive(Default)]
struct AttributeList {
    count: u16,
    reserved: u16,
    common: u32,
    volume: u32,
    folder: u32,
    file: u32,
    fork: u32,
}

/// What `getattrlist` writes for `ATTR_VOL_CAPABILITIES`: its length and `vol_capabilities_attr_t`.
#[repr(C)]
#[derive(Default)]
struct VolumeAnswer {
    length: u32,
    capabilities: [u32; 4],
    valid: [u32; 4],
}

const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_VOL_INFO: u32 = 0x8000_0000;
const ATTR_VOL_CAPABILITIES: u32 = 0x0002_0000;
const VOL_CAPABILITIES_INTERFACES: usize = 1;
const VOL_CAP_INT_RENAME_SWAP: u32 = 0x0004_0000;

const X_OK: c_int = 1;
const W_OK: c_int = 1 << 1;
const R_OK: c_int = 1 << 2;

const RENAME_SWAP: c_uint = 0x0000_0002;
const RENAME_EXCL: c_uint = 0x0000_0004;

// <sys/errno.h> on Darwin.
const EPERM: i32 = 1;
const EACCES: i32 = 13;
const EXDEV: i32 = 18;
const EINVAL: i32 = 22;
const ENOSPC: i32 = 28;
const EROFS: i32 = 30;
const ENOTSUP: i32 = 45;

/// Whether the volume of `path` says it can swap two names. FAT32 on macOS 15 and 26 says no, but answers
/// `RENAME_SWAP` with success and does a plain rename, which destroys the file at the target. So every swap
/// asks first, and each time anew: another volume can be at the same place later.
pub fn can_swap(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let asked = AttributeList {
        count: ATTR_BIT_MAP_COUNT,
        volume: ATTR_VOL_INFO | ATTR_VOL_CAPABILITIES,
        ..AttributeList::default()
    };
    let mut answer = VolumeAnswer::default();
    // SAFETY: the path is NUL-terminated, and `answer` is writable and of the size given.
    let answered = unsafe {
        getattrlist(
            path.as_ptr(),
            &asked,
            &mut answer,
            size_of::<VolumeAnswer>(),
            0,
        )
    } == 0;
    let of = VOL_CAPABILITIES_INTERFACES;
    answered && answer.valid[of] & answer.capabilities[of] & VOL_CAP_INT_RENAME_SWAP != 0
}

fn rename_with(from: &Path, to: &Path, flags: c_uint) -> io::Result<()> {
    let to_c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (to_c(from)?, to_c(to)?);
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    if unsafe { renamex_np(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Fails if anything has the name `to`, even if it only just appeared.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    rename_with(from, to, RENAME_EXCL)
}

/// Exchanges the directory entries `left` and `right` in one step: either
/// both moved or neither did, whatever interrupts the process.
pub(crate) fn exchange(left: &Path, right: &Path) -> Result<(), Error> {
    if fs::symlink_metadata(right).is_ok() && !can_swap(right) {
        return Err(Error::new(
            Reason::SwapUnsupported,
            format!("the volume of {} cannot swap two names", right.display()),
        ));
    }
    rename_with(left, right, RENAME_SWAP).map_err(|error| {
        Error::new(
            classify(&error),
            format!(
                "exchanging {} and {}: {error}",
                left.display(),
                right.display()
            ),
        )
    })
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
    check_access(path, W_OK)
}

/// Whether this user may list `dir` and make and remove files in it.
pub(crate) fn check_usable(dir: &Path) -> io::Result<()> {
    if !fs::metadata(dir)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    check_access(dir, R_OK | W_OK | X_OK)
}

pub(crate) fn this_user() -> u32 {
    // SAFETY: it has no arguments and cannot fail.
    unsafe { geteuid() }
}

fn check_access(path: &Path, mode: c_int) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: a NUL-terminated string that outlives the call.
    if unsafe { access(path.as_ptr(), mode) } == 0 {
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
