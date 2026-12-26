//! Whether this user can get a setup past the question for an administrator.

use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TokenElevation, TokenElevationType, TokenElevationTypeLimited,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::successor::registry_value;
use super::{ENGINE_EXECUTABLE, Scope, installed_scope};
use crate::{Blocked, Identity, Problem};

/// What stands in the way of the setup that replaces `install_dir`. An
/// installation for all users needs an administrator. Windows asks for one,
/// except where the policy refuses standard users without a question.
pub fn obstacle(install_dir: &Path) -> Option<Blocked> {
    match scope(install_dir) {
        Ok(Scope::ThisUser) => None,
        Ok(Scope::AllUsers) => refused(),
        Err(blocked) => Some(blocked),
    }
}

/// Which installation of this app `install_dir` is.
pub(super) fn scope(install_dir: &Path) -> Result<Scope, Blocked> {
    let key = Identity::THIS_BUILD.windows_setup_key();
    let recorded = |root| registry_value(root, &format!(r"Software\{key}"), "InstallLocation");
    installed_scope(
        install_dir,
        recorded(HKEY_CURRENT_USER),
        recorded(HKEY_LOCAL_MACHINE),
    )
}

/// Whether the app in `install_dir` is all there. The version it shows proves
/// nothing, because the program alone can be the new one. Setup keeps a folder in
/// its record from the first move until every file in it is proven
/// (`build/installer.nsh`), however the app came to be started. `None` if that
/// cannot be read.
pub fn complete(install_dir: &Path) -> Option<bool> {
    if !install_dir.join(ENGINE_EXECUTABLE).is_file() {
        return Some(false);
    }
    let ours = fs::canonicalize(install_dir).ok()?;
    let record = format!(
        r"Software\{}-setup",
        Identity::THIS_BUILD.windows_setup_key()
    );
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let folder = registry_value(root, &record, "Folder").ok()?;
        if folder.is_some_and(|folder| fs::canonicalize(folder).is_ok_and(|dir| dir == ours)) {
            return Some(false);
        }
    }
    Some(true)
}

/// The obstacle of any setup for all users.
pub(super) fn refused() -> Option<Blocked> {
    (standard_user().unwrap_or(false) && asks_no_one()).then(|| {
        Blocked::new(
            Problem::NeedsAdministrator,
            "the policy refuses elevation of standard users (ConsentPromptBehaviorUser=0)",
        )
    })
}

/// Neither elevated nor an administrator who only has to agree.
fn standard_user() -> io::Result<bool> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the pseudo handle needs no closing; `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a valid handle this process just opened and owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    query(&token, TokenElevation, &mut elevation)?;
    let mut kind: TOKEN_ELEVATION_TYPE = 0;
    query(&token, TokenElevationType, &mut kind)?;
    Ok(elevation.TokenIsElevated == 0 && kind != TokenElevationTypeLimited)
}

fn query<T>(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS, value: &mut T) -> io::Result<()> {
    let mut length = 0;
    // SAFETY: `value` is writable memory of the stated size, and both callers
    // pass the plain structure that belongs to `class`.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (value as *mut T).cast::<c_void>(),
            size_of::<T>() as u32,
            &mut length,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn asks_no_one() -> bool {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let key = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
    let name = wide("ConsentPromptBehaviorUser");
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: NUL-terminated names and a writable buffer of the stated size.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut bytes,
        )
    };
    status == ERROR_SUCCESS && value == 0
}
