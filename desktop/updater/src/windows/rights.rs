//! Whether this user can get a setup past the question for an administrator.

use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TokenElevation, TokenElevationType, TokenElevationTypeLimited,
};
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
    let key = format!(
        r"Software\{}-setup",
        Identity::THIS_BUILD.windows_setup_key()
    );
    let registered = scope(install_dir);
    let (user, all) = (HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE);
    for (hive, root, other) in [(Scope::ThisUser, user, all), (Scope::AllUsers, all, user)] {
        match self::record(install_dir, root, other, &key) {
            Ok(Record::Settled) => {}
            Ok(Record::Doubtful) => {
                unclear = Some(format!(
                    "a proof does not name the record of setup for {hive:?}"
                ));
            }
            // A setup for the other scope has installed here at some time, without a
            // word on which of the two came last.
            Ok(Record::Open) if registered.as_ref().is_ok_and(|scope| *scope != hive) => {
                unclear = Some(format!("a record of a setup for {hive:?} is left"));
            }
            Ok(Record::Open) => {
                return Installation::Incomplete(format!(
                    "setup for {hive:?} did not prove the version in place"
                ));
            }
            Err(error) => unclear = Some(format!("the record of setup for {hive:?}: {error}")),
        }
    }
    unclear.map_or(Installation::Whole, Installation::Unknown)
}

/// What the record under `root` says of a setup in `install_dir`.
enum Record {
    /// There is none for this folder, or the version there is proven since.
    Settled,
    Open,
    /// The other scope has proven a version there, and nobody can say when.
    Doubtful,
}

/// A proof names the record that it settles by its `Id`: `WholeId` in the same record,
/// which setup removes before it begins again, and `AnswerAt` in the record of the other
/// scope, because only an administrator may change the one for all users. Setups up to
/// 0.2.0 write no `Id`, only times, and a clock can be set back. So their time counts
/// only in the own record, and any other proof for this folder leaves doubt, unless it
/// names another record in full: that one was there before.
fn record(install_dir: &Path, root: HKEY, other: HKEY, key: &str) -> io::Result<Record> {
    let Some(folder) = registry_value(root, key, "Folder")? else {
        return Ok(Record::Settled);
    };
    let here = fs::canonicalize(install_dir);
    let names_it = |folder: &str| match fs::canonicalize(folder) {
        Ok(dir) => match &here {
            Ok(here) => Ok(dir == *here),
            Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    };
    if !names_it(&folder)? {
        return Ok(Record::Settled);
    }
    let text = |root, name| -> io::Result<String> {
        Ok(registry_value(root, key, name)?.unwrap_or_default())
    };
    let since = text(root, "Since")?;
    let id = record_id(root, key)?;
    let own = || -> io::Result<bool> {
        if text(root, "Whole")? != folder {
            return Ok(false);
        }
        if let Some(id) = &id {
            return Ok(text(root, "WholeId")? == *id);
        }
        let times = (text(root, "WholeAt")?.parse::<u64>(), since.parse::<u64>());
        Ok(matches!(times, (Ok(proof), Ok(since)) if proof > since))
    };
    // What the other scope says of this folder: its proof, and the record it names.
    let answer = (text(other, "Answer"), text(other, "AnswerAt"));
    let answered = matches!((&answer, &id), ((Ok(at), Ok(named)), Some(id))
        if *at == folder && named == id);
    // One proof is enough, whatever cannot be read elsewhere.
    let own = own();
    if answered || matches!(own, Ok(true)) {
        return Ok(Record::Settled);
    }
    own?;
    let about = |folder: &str, time: &str| {
        if folder.is_empty() {
            Ok(!time.is_empty())
        } else {
            names_it(folder)
        }
    };
    let (at, named) = (answer.0?, answer.1?);
    let another = !at.is_empty() && !named.is_empty() && named != since;
    let doubt = (!another && about(&at, &named)?)
        || about(&text(other, "Whole")?, &text(other, "WholeAt")?)?;
    Ok(if doubt {
        Record::Doubtful
    } else {
        Record::Open
    })
}

/// The `Id` of the record under `root`. A setup of 0.2.0 leaves the one of an earlier
/// record behind, but not its `Since`, which the `Id` begins with.
pub(super) fn record_id(root: HKEY, key: &str) -> io::Result<Option<String>> {
    let (id, since) = (
        registry_value(root, key, "Id")?,
        registry_value(root, key, "Since")?,
    );
    Ok(id.zip(since).and_then(|(id, since)| {
        let rest = id.strip_prefix(&since)?;
        (!since.is_empty() && rest.starts_with('-')).then_some(id)
    }))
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
