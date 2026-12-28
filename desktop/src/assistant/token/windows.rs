//! Verify the file we read, and give new files a protected DACL at creation.
use super::{File, Path, io};
use std::{
    ffi::CStr,
    os::windows::{
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{Authorization::*, *},
    Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, GetVolumeInformationByHandleW,
    },
    System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, FILE_PERSISTENT_ACLS,
    },
};

#[derive(Debug)]
pub struct TokenStorage(pub io::Error);
impl std::error::Error for TokenStorage {}
impl std::fmt::Display for TokenStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

fn user(buffer: &mut [u64; 32]) -> io::Result<PSID> {
    // SAFETY: GetCurrentProcessToken's pseudo-handle needs no closing. TOKEN_USER and
    // its SID fit in this aligned buffer, which the caller keeps alive for the SID.
    let token = -4isize as _;
    let data = buffer.as_mut_ptr().cast();
    let size = std::mem::size_of_val(buffer) as u32;
    unsafe {
        if GetTokenInformation(token, TokenUser, data, size, &mut 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((*data.cast::<TOKEN_USER>()).User.Sid)
    }
}

pub(super) fn volume_flags(file: &File) -> io::Result<u32> {
    let mut flags = 0;
    let handle = file.as_raw_handle();
    let (name, number) = (null_mut(), null_mut());
    // SAFETY: the file stays open and only the flags output is requested.
    if unsafe {
        GetVolumeInformationByHandleW(handle, name, 0, number, number, &mut flags, name, 0)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

pub(super) fn private(
    file: File,
    flags: fn(&File) -> io::Result<u32>,
) -> io::Result<Option<(File, bool)>> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    if flags(&file)? & FILE_PERSISTENT_ACLS == 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut buffer = [0; 32];
    let me = user(&mut buffer)?;
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
    let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // This handle has no ACCESS_SYSTEM_SECURITY. Make Windows deny one real query.
    #[cfg(test)]
    let info = if crate::store::drill::point("mcp-token-query").is_err() {
        info | SACL_SECURITY_INFORMATION
    } else {
        info
    };
    // SAFETY: Windows returns owner and ACL within sd. Inspect only standard allow
    // ACEs as ACCESS_ALLOWED_ACE and finish all SID comparisons before freeing sd.
    unsafe {
        let status = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            info,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let trusted = |sid| {
            EqualSid(sid, me) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        };
        let result = (|| {
            let mut control = 0;
            if GetSecurityDescriptorControl(sd, &mut control, &mut 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            if owner.is_null() || !trusted(owner) || acl.is_null() {
                return Ok(None);
            }
            for i in 0..(*acl).AceCount {
                let mut entry = null_mut();
                if GetAce(acl, i.into(), &mut entry) == 0 {
                    return Err(io::Error::last_os_error());
                }
                match u32::from((*entry.cast::<ACE_HEADER>()).AceType) {
                    ACCESS_DENIED_ACE_TYPE => continue,
                    ACCESS_ALLOWED_ACE_TYPE => {
                        let sid = (&raw mut (*entry.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast();
                        if !trusted(sid) && IsWellKnownSid(sid, WinCreatorOwnerRightsSid) == 0 {
                            return Ok(None);
                        }
                    }
                    _ => return Ok(None),
                }
            }
            Ok(Some((file, control & SE_DACL_PROTECTED != 0)))
        })();
        LocalFree(sd);
        result
    }
}

pub(super) fn create(path: &Path, flags: fn(&File) -> io::Result<u32>) -> io::Result<File> {
    let path = crate::store::fsio::wide(path)?;
    let mut buffer = [0; 32];
    let me = user(&mut buffer)?;
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    // SAFETY: Windows returns a NUL-terminated ASCII SID. Free both allocations
    // after use, preserving CreateFileW's error, and take ownership of the handle once.
    let file = unsafe {
        let mut text = null_mut();
        if ConvertSidToStringSidA(me, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid = CStr::from_ptr(text.cast()).to_string_lossy();
        let sddl = format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;FA;;;BA)\0");
        LocalFree(text.cast());
        #[cfg(test)]
        let sddl = match super::windows_tests::CREATED_DACL.take() {
            Some(dacl) => sddl.replacen("D:P", dacl, 1),
            None => sddl,
        };
        if ConvertStringSecurityDescriptorToSecurityDescriptorA(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut attrs.lpSecurityDescriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let access = GENERIC_READ | GENERIC_WRITE;
        let handle = CreateFileW(path.as_ptr(), access, 0, &attrs, CREATE_NEW, 0, null_mut());
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(attrs.lpSecurityDescriptor);
        result?
    };
    // A volume may accept the descriptor without retaining it. Check before writing.
    match private(file, flags)? {
        Some((file, true)) => Ok(file),
        _ => Err(io::ErrorKind::PermissionDenied.into()),
    }
}
