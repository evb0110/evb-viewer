//! Credential Manager generic credentials, one per account, stored for this
//! user on this machine.
use super::{Credentials, Failure};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND,
        GetLastError,
    },
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    },
};

pub struct CredentialManager;

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

fn target(service: &str, account: &str) -> Vec<u16> {
    wide(&format!("{service}/{account}"))
}

fn failure(code: u32) -> Failure {
    match code {
        ERROR_CANCELLED => Failure::Cancelled,
        ERROR_ACCESS_DENIED => Failure::Denied,
        ERROR_NO_SUCH_LOGON_SESSION => {
            Failure::Unavailable("no logon session for Credential Manager".into())
        }
        other => Failure::Failed(format!("Credential Manager error {other}")),
    }
}

impl Credentials for CredentialManager {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
        let target = target(service, account);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name; CredFree releases what CredReadW returns.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            let code = unsafe { GetLastError() };
            return if code == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(failure(code))
            };
        }
        let value = unsafe {
            let credential = &*found;
            std::slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            )
            .to_vec()
        };
        unsafe { CredFree(found.cast()) };
        String::from_utf8(value)
            .map(Some)
            .map_err(|_| Failure::Failed("credential is not text".into()))
    }

    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure> {
        let target = target(service, account);
        let comment = wide(label);
        let user = wide(account);
        let mut blob = secret.as_bytes().to_vec();
        let credential = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_ptr() as *mut u16,
            Comment: comment.as_ptr() as *mut u16,
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: user.as_ptr() as *mut u16,
        };
        // SAFETY: every pointer outlives the call.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(failure(unsafe { GetLastError() }));
        }
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
        let target = target(service, account);
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let code = unsafe { GetLastError() };
            if code != ERROR_NOT_FOUND {
                return Err(failure(code));
            }
        }
        Ok(())
    }
}
