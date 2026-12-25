//! Who may open a saved file. A Save puts a new file in place, which starts with the rights its folder gives
//! and the reader's own group. It gets the rights of the file it replaces before it takes the name, and where
//! one of them cannot be kept, fewer people may open it, never more. Windows is the exception: a server can
//! refuse any change of an access list. There the Save goes on with the rights of the folder, and the reader is
//! told if the file had rights of its own.
//!
//! The owner becomes the reader who saved, as only an administrator may give a file away.

use std::io;
use std::path::Path;

/// Refuses a file whose access list forbids the reader to delete it, before anything is staged: it could not
/// be replaced, and a staged copy with the same list could not be removed again.
#[cfg(not(windows))]
pub fn assert_removable(destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    list::assert_removable(destination)?;
    #[cfg(not(target_os = "macos"))]
    let _ = destination;
    Ok(())
}

#[cfg(windows)]
pub fn assert_removable(destination: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let opened = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(destination);
    match opened {
        Err(error) if error.raw_os_error() == Some(5) => Err(error),
        // A file another program holds is the replacement's to retry.
        _ => Ok(()),
    }
}

/// Gives the staged file at `temp` the group, access list and mode of the file at `destination`, if there is
/// one. Refuses when `temp` would stay open to more people, so it never answers that rights were lost.
#[cfg(unix)]
pub fn keep(destination: &Path, temp: &Path) -> io::Result<bool> {
    keep_with(destination, temp, |file, mode| {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
    })?;
    Ok(false)
}

#[cfg(unix)]
fn keep_with(
    destination: &Path,
    temp: &Path,
    set_mode: impl FnOnce(&std::fs::File, u32) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let Ok(replaced) = std::fs::metadata(destination) else {
        return Ok(());
    };
    let staged = std::fs::File::open(temp)?;
    let mut mode = replaced.mode() & 0o7777;
    let grouped = staged.metadata()?.gid() == replaced.gid()
        || std::os::unix::fs::fchown(&staged, None, Some(replaced.gid())).is_ok();
    if !grouped {
        // The group bits would name other people: they get no more than everyone does.
        mode &= !0o070 | ((mode & 0o007) << 3);
    }
    let listed = std::fs::File::open(destination).and_then(|from| list::copy(&from, &staged));
    if let Err(error) = &listed {
        // The mode alone can grant what the list denies.
        log::warn!("Cannot keep the access list of a saved file: {error}");
        mode &= !0o077;
    }
    let found = staged.metadata()?.mode() & 0o7777;
    if found == mode {
        return Ok(());
    }
    match set_mode(&staged, mode) {
        // Some volumes refuse any change of the mode (ED-22): fine while nobody gains access.
        Err(error) if found & !mode & 0o077 == 0 => {
            log::warn!("Cannot keep the mode of a saved file: {error}");
            Ok(())
        }
        result => result,
    }
}

#[cfg(target_os = "linux")]
mod list {
    use crate::store::attributes::sys;
    use std::fs::File;
    use std::io;

    const NAME: &std::ffi::CStr = c"system.posix_acl_access";

    pub fn copy(from: &File, to: &File) -> io::Result<()> {
        let read = |file: &File| match sys::get(file, NAME) {
            Ok(list) => Ok(Some(list)),
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ENODATA | libc::ENOTSUP | libc::ENOSYS)
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        };
        let wanted = read(from)?;
        if read(to)? == wanted {
            return Ok(());
        }
        match wanted {
            Some(list) => sys::set(to, NAME, &list),
            None => sys::remove(to, NAME),
        }
    }
}

#[cfg(target_os = "macos")]
mod list {
    use std::ffi::{CString, c_int, c_uint, c_void};
    use std::fs::File;
    use std::io;
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    use std::path::Path;

    const ACL_TYPE_EXTENDED: c_uint = 0x100;
    const DELETE_OK: c_int = 1 << 12;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_uint) -> *mut c_void;
        fn acl_set_fd_np(fd: c_int, list: *mut c_void, kind: c_uint) -> c_int;
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_free(list: *mut c_void) -> c_int;
    }

    struct List(*mut c_void);

    impl Drop for List {
        fn drop(&mut self) {
            // SAFETY: the list came from this library, is not null and is freed once.
            unsafe { acl_free(self.0) };
        }
    }

    fn read(file: &File) -> io::Result<Option<List>> {
        // SAFETY: the descriptor is open for the call.
        let list = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if !list.is_null() {
            return Ok(Some(List(list)));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTSUP) => Ok(None),
            _ => Err(error),
        }
    }

    pub fn assert_removable(path: &Path) -> io::Result<()> {
        if !File::open(path).is_ok_and(|file| matches!(read(&file), Ok(Some(_)))) {
            return Ok(());
        }
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the path is NUL-terminated.
        if unsafe { libc::access(path.as_ptr(), DELETE_OK) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => Err(error),
            _ => Ok(()),
        }
    }

    pub fn copy(from: &File, to: &File) -> io::Result<()> {
        let list = match read(from)? {
            Some(list) => list,
            None if read(to)?.is_none() => return Ok(()),
            None => {
                // SAFETY: takes no pointer.
                let empty = unsafe { acl_init(0) };
                if empty.is_null() {
                    return Err(io::Error::last_os_error());
                }
                List(empty)
            }
        };
        // SAFETY: the descriptor is open and the list valid for the call.
        if unsafe { acl_set_fd_np(to.as_raw_fd(), list.0, ACL_TYPE_EXTENDED) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
mod list {
    pub fn copy(_from: &std::fs::File, _to: &std::fs::File) -> std::io::Result<()> {
        Ok(())
    }
}

/// Gives the staged file at `temp` the access list of the file at `destination`, if there is one, exactly as
/// it is: also entries it inherited from a folder it was moved out of. A volume that refuses the list does not
/// fail the Save. Answers whether the file lost rights of its own that way and has those of its folder.
#[cfg(windows)]
pub fn keep(destination: &Path, temp: &Path) -> io::Result<bool> {
    if !destination.exists() {
        return Ok(false);
    }
    let mut own = false;
    let kept = (|| {
        let wanted = list::read(destination)?;
        let given = list::read(temp)?;
        if given == wanted {
            return Ok(());
        }
        own = has_own_rights(&wanted);
        crate::store::drill::point("access-list")?;
        list::set(temp, wanted)?;
        // Some servers accept a list and ignore it.
        if list::read(temp).is_ok_and(|found| found == given) {
            return Err(io::Error::other("the volume ignored the access list"));
        }
        Ok(())
    })();
    if let Err(error) = &kept {
        log::warn!("Cannot keep the access list of a saved file: {error}");
    }
    Ok(kept.is_err() && own)
}

/// Whether a self-relative security descriptor holds rights that do not come from a folder: entries set on the
/// file itself, or a list cut off from its folder.
#[cfg(any(windows, test))]
fn has_own_rights(descriptor: &[u64]) -> bool {
    const PRESENT: usize = 0x4;
    const PROTECTED: usize = 0x1000;
    const INHERITED: u8 = 0x10;
    let bytes: Vec<u8> = descriptor
        .iter()
        .flat_map(|part| part.to_ne_bytes())
        .collect();
    let short = |at: usize| {
        let pair = bytes.get(at..at + 2)?;
        Some(usize::from(u16::from_le_bytes([pair[0], pair[1]])))
    };
    let control = short(2).unwrap_or(0);
    if control & PROTECTED != 0 {
        return true;
    }
    // The offset of the list, its number of entries behind its size, and the flags and size of each entry.
    let own = || {
        let start = short(16)? | (short(18)? << 16);
        if control & PRESENT == 0 || start == 0 {
            return None;
        }
        let mut entry = start + 8;
        for _ in 0..short(start + 4)? {
            if bytes.get(entry + 1)? & INHERITED == 0 {
                return Some(true);
            }
            entry += short(entry + 2)?;
        }
        None
    };
    own().unwrap_or(false)
}

#[cfg(windows)]
mod list {
    use crate::store::fsio;
    use std::io;
    use std::path::Path;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetFileSecurityW, SE_DACL_AUTO_INHERIT_REQ,
        SE_DACL_AUTO_INHERITED, SetFileSecurityW,
    };

    /// A self-relative security descriptor that holds the access list alone, aligned as the calls want it.
    pub fn read(path: &Path) -> io::Result<Vec<u64>> {
        let path = fsio::wide(path)?;
        let mut needed = 0;
        // SAFETY: the path is NUL-terminated, and a buffer of no bytes is only asked for its size.
        unsafe {
            GetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut descriptor = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: the buffer holds at least `needed` bytes.
        let read = unsafe {
            GetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(descriptor)
    }

    pub fn set(path: &Path, mut descriptor: Vec<u64>) -> io::Result<()> {
        // The control word is the second half of the first four bytes. The system keeps the mark that entries
        // are inherited only when it is asked for.
        let control = u64::from(SE_DACL_AUTO_INHERITED) << 16;
        if descriptor[0] & control != 0 {
            descriptor[0] |= u64::from(SE_DACL_AUTO_INHERIT_REQ) << 16;
        }
        let path = fsio::wide(path)?;
        // SAFETY: the path is NUL-terminated and the descriptor is one `read` answered.
        let set = unsafe {
            SetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(),
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
