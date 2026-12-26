//! Whether this user can get a setup past the question for an administrator.

use std::ffi::{OsString, c_void};
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TokenElevation, TokenElevationType, TokenElevationTypeLimited,
};
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenMutexW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE,
};

use super::successor::registry_value;
use super::{ENGINE_EXECUTABLE, Installation, Scope, installed_scope};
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

/// What keeps `setup` from repairing itself after a cut. A setup for this user writes its
/// command for the next sign-in and changes nothing without it, so it must fit before the
/// app closes. One for all users is started by a person.
pub fn repair_obstacle(install_dir: &Path, setup: &Path) -> Option<Blocked> {
    if matches!(scope(install_dir), Ok(Scope::AllUsers)) {
        return None;
    }
    let fits = |path: &Path| super::repair_command(path).is_some();
    if fits(setup) || short_path(setup).is_ok_and(|short| fits(&short)) {
        return None;
    }
    Some(Blocked::new(
        Problem::ByHand,
        format!("the path is too long for a repair: {}", setup.display()),
    ))
}

/// As setup asks for it. A drive without short names gives the same path.
fn short_path(path: &Path) -> io::Result<PathBuf> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut short = vec![0u16; 1024];
    // SAFETY: a NUL-terminated name and a writable buffer of the stated size.
    let length =
        unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
    match length as usize {
        0 => Err(io::Error::last_os_error()),
        length if length < short.len() => Ok(OsString::from_wide(&short[..length]).into()),
        _ => Err(io::ErrorKind::InvalidFilename.into()),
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
/// its record while it works on it, and writes `Whole` once every file is proven
/// (`build/installer.nsh`), however the app came to be started.
pub fn installation(install_dir: &Path) -> Installation {
    // Asked first: what is left once setup has ended is final.
    let at_work = setup_runs();
    match judge(install_dir) {
        Installation::Incomplete(_) | Installation::Unknown(_) if at_work => Installation::AtWork,
        judged => judged,
    }
}

fn judge(install_dir: &Path) -> Installation {
    let mut unclear = None;
    match fs::metadata(install_dir.join(ENGINE_EXECUTABLE)) {
        Ok(file) if file.is_file() => {}
        Ok(_) => return Installation::Incomplete("the engine is no file".to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Installation::Incomplete("the engine is not there".to_owned());
        }
        Err(error) => unclear = Some(format!("the engine: {error}")),
    }
    let record = format!(
        r"Software\{}-setup",
        Identity::THIS_BUILD.windows_setup_key()
    );
    let registered = scope(install_dir);
    let (user, all) = (HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE);
    for (hive, root, other) in [(Scope::ThisUser, user, all), (Scope::AllUsers, all, user)] {
        match open_record(install_dir, root, other, &record) {
            Ok(false) => {}
            // A setup for the other scope has installed here at some time, without a
            // word on which of the two came last.
            Ok(true) if registered.as_ref().is_ok_and(|scope| *scope != hive) => {
                unclear = Some(format!("a record of a setup for {hive:?} is left"));
            }
            Ok(true) => {
                return Installation::Incomplete(format!(
                    "setup for {hive:?} did not prove the version in place"
                ));
            }
            Err(error) => unclear = Some(format!("the record of setup for {hive:?}: {error}")),
        }
    }
    unclear.map_or(Installation::Whole, Installation::Unknown)
}

/// Whether setup has started on this folder and not proven it whole since. Setup of
/// either scope writes its proof into its own record, because only an administrator
/// may change the one for all users. `Since` and `WholeAt` are times of Windows, and
/// without them there is no proof.
fn open_record(install_dir: &Path, root: HKEY, other: HKEY, record: &str) -> io::Result<bool> {
    let Some(folder) = registry_value(root, record, "Folder")? else {
        return Ok(false);
    };
    match fs::canonicalize(&folder) {
        Ok(dir) if dir == fs::canonicalize(install_dir)? => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let time = |root, name| -> io::Result<Option<u64>> {
        Ok(registry_value(root, record, name)?.and_then(|time| time.parse().ok()))
    };
    let since = time(root, "Since")?;
    let proven = |root| -> io::Result<bool> {
        Ok(
            registry_value(root, record, "Whole")?.as_deref() == Some(folder.as_str())
                && time(root, "WholeAt")?
                    .zip(since)
                    .is_some_and(|(proof, since)| proof > since),
        )
    };
    // One proof is enough, whatever cannot be read in the other record.
    match (proven(root), proven(other)) {
        (Ok(true), _) | (_, Ok(true)) => Ok(false),
        (own, other) => Ok(!(own? || other?)),
    }
}

/// Whether a setup of this app runs in this session. It holds a mutex with the
/// name of its key until its process ends.
pub fn setup_runs() -> bool {
    let name: Vec<u16> = Identity::THIS_BUILD
        .windows_setup_key()
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: a NUL-terminated name. The handle is closed once.
    unsafe {
        let mutex = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
        if mutex.is_null() {
            // One that may not be opened is there.
            return GetLastError() != ERROR_FILE_NOT_FOUND;
        }
        CloseHandle(mutex);
    }
    true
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
