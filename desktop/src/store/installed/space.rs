use std::{io, path::Path};

/// A new namespace has no directory yet. Query its nearest existing ancestor
/// so the free-space check runs on the right volume without creating anything.
pub(super) fn available(path: &Path) -> io::Result<u64> {
    for candidate in path.ancestors() {
        if candidate.try_exists()? {
            return on_volume(candidate);
        }
    }
    Err(io::Error::other("cannot identify the profile volume"))
}

#[cfg(unix)]
fn on_volume(path: &Path) -> io::Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut info = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the name is NUL-terminated and the writable output is a
    // statvfs. POSIX initializes it only on success.
    if unsafe { libc::statvfs(name.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded.
    let info = unsafe { info.assume_init() };
    #[allow(
        clippy::unnecessary_cast,
        reason = "the two libc field widths vary by target"
    )]
    Ok((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}

#[cfg(windows)]
fn on_volume(path: &Path) -> io::Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: wide is NUL-terminated and the only requested output is a u64.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}
