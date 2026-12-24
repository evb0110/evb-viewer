//! The attributes a reader gives a file, such as tags and comments, which a Save must keep although it
//! puts a new file in place. Only names the reader owns are kept. Security marks (`security.*`,
//! `system.*`, `trusted.*`, `com.apple.quarantine`, `Zone.Identifier`) say where bytes came from or who may
//! use them: a new file never gets them from the one it replaces.
//!
//! Windows keeps nothing. Explorer stores no tags or comments for a PDF outside its bytes, and the one
//! common alternate stream is `Zone.Identifier`. `ReplaceFileW` would carry that along with the old access
//! list, and cannot keep a displaced file another program changed meanwhile the way the store does.

use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_owned_by_reader(name: &[u8]) -> bool {
    #[cfg(target_os = "macos")]
    return matches!(
        name,
        b"com.apple.metadata:_kMDItemUserTags"
            | b"com.apple.metadata:kMDItemFinderComment"
            // The label colour, and the custom icon with its flag.
            | b"com.apple.FinderInfo"
            | b"com.apple.ResourceFork"
    );
    #[cfg(target_os = "linux")]
    {
        // Samba keeps Windows streams, the mark of the web among them, under `user.` names.
        let lower = name.to_ascii_lowercase();
        let contains = |mark: &[u8]| lower.windows(mark.len()).any(|part| part == mark);
        name.starts_with(b"user.") && !contains(b"zone.identifier") && !contains(b"quarantine")
    }
}

/// Gives the staged file at `temp` the reader's attributes of the file at `destination`, and no other
/// ones: a copy of an earlier revision can carry tags the reader has removed since. Best effort, as a
/// volume without attributes must not fail the Save.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn keep(destination: &Path, temp: &Path) {
    let kept = (|| {
        let (from, to) = (
            std::fs::File::open(destination)?,
            std::fs::File::open(temp)?,
        );
        let wanted = sys::list(&from)?;
        for name in sys::list(&to)? {
            if is_owned_by_reader(name.to_bytes()) && !wanted.contains(&name) {
                sys::remove(&to, &name)?;
            }
        }
        let mut result = Ok(());
        for name in wanted {
            if is_owned_by_reader(name.to_bytes()) {
                // One the volume refuses does not cost the others.
                result = sys::get(&from, &name)
                    .and_then(|value| sys::set(&to, &name, &value))
                    .and(result);
            }
        }
        result
    })();
    if let Err(error) = kept {
        log::warn!("Cannot keep every attribute of the saved file: {error}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn keep(_destination: &Path, _temp: &Path) {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod sys {
    use std::ffi::{CStr, CString};
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    /// Asks for the size, then reads; again when the value grew in between.
    fn sized(call: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
        loop {
            let size = call(std::ptr::null_mut(), 0);
            let size = usize::try_from(size).map_err(|_| io::Error::last_os_error())?;
            let mut bytes = vec![0; size];
            if size == 0 {
                return Ok(bytes);
            }
            match usize::try_from(call(bytes.as_mut_ptr(), size)) {
                Ok(read) => {
                    bytes.truncate(read);
                    return Ok(bytes);
                }
                Err(_) => {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ERANGE) {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub fn list(file: &File) -> io::Result<Vec<CString>> {
        let fd = file.as_raw_fd();
        let names = sized(|buffer, size| {
            // SAFETY: the descriptor is open, and the buffer holds `size` bytes or is null for a query.
            unsafe {
                #[cfg(target_os = "macos")]
                return libc::flistxattr(fd, buffer.cast(), size, 0);
                #[cfg(target_os = "linux")]
                return libc::flistxattr(fd, buffer.cast(), size);
            }
        })?;
        Ok(names
            .split_inclusive(|byte| *byte == 0)
            .filter_map(|name| CStr::from_bytes_with_nul(name).ok())
            .map(CStr::to_owned)
            .collect())
    }

    pub fn get(file: &File, name: &CStr) -> io::Result<Vec<u8>> {
        let fd = file.as_raw_fd();
        sized(|buffer, size| {
            // SAFETY: as in `list`; the name is NUL-terminated.
            unsafe {
                #[cfg(target_os = "macos")]
                return libc::fgetxattr(fd, name.as_ptr(), buffer.cast(), size, 0, 0);
                #[cfg(target_os = "linux")]
                return libc::fgetxattr(fd, name.as_ptr(), buffer.cast(), size);
            }
        })
    }

    pub fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
        let (fd, bytes, size) = (file.as_raw_fd(), value.as_ptr().cast(), value.len());
        // SAFETY: the descriptor is open, the name NUL-terminated, and the value holds `size` bytes.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            let result = libc::fsetxattr(fd, name.as_ptr(), bytes, size, 0, 0);
            #[cfg(target_os = "linux")]
            let result = libc::fsetxattr(fd, name.as_ptr(), bytes, size, 0);
            result
        };
        answer(result)
    }

    pub fn remove(file: &File, name: &CStr) -> io::Result<()> {
        let fd = file.as_raw_fd();
        // SAFETY: the descriptor is open and the name NUL-terminated.
        let result = unsafe {
            #[cfg(target_os = "macos")]
            let result = libc::fremovexattr(fd, name.as_ptr(), 0);
            #[cfg(target_os = "linux")]
            let result = libc::fremovexattr(fd, name.as_ptr());
            result
        };
        answer(result)
    }

    fn answer(result: i32) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}
