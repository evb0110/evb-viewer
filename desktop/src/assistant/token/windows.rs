//! Protect the file at creation, even in a profile moved to a shared folder.
use super::{File, Path, io};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{CREATE_NEW, CreateFileW, GetVolumeInformationByHandleW},
    System::SystemServices::FILE_PERSISTENT_ACLS,
};

#[derive(Debug)]
pub struct TokenStorage(pub io::Error);
impl std::error::Error for TokenStorage {}
impl std::fmt::Display for TokenStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

pub(super) fn volume_flags(file: &File) -> io::Result<u32> {
    let mut flags = 0;
    // SAFETY: the file stays open, and only the flags output is requested.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

pub(super) fn create(path: &Path, flags: fn(&File) -> io::Result<u32>) -> io::Result<File> {
    let path = crate::store::fsio::wide(path)?;
    // Protected DACL. Only the file owner, SYSTEM and local administrators have full access.
    let sddl = windows_sys::w!("D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)");
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    // SAFETY: both strings are NUL terminated. Windows allocates the descriptor
    // for CreateFileW only. Capture the error before LocalFree and own the handle once.
    let file = unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl,
            SDDL_REVISION_1,
            &mut attrs.lpSecurityDescriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            &attrs,
            CREATE_NEW,
            0,
            null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(attrs.lpSecurityDescriptor);
        result?
    };
    // Check the actual volume before writing any bytes, including through a junction.
    if flags(&file)? & FILE_PERSISTENT_ACLS == 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(file)
}
