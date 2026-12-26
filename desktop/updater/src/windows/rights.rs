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
/// which setup removes before it begins again, and `Answer` in the record of the other
/// scope, because only an administrator may change the one for all users. Setups up to
/// 0.2.0 write no `Id`, only times, and a clock can be set back. So their time counts
/// only in the own record, and any other proof for this folder leaves doubt. So does an
/// answer that names only the time of a record, or with `*` any record.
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
    let own = || -> io::Result<Record> {
        if text(root, "Whole")? != folder {
            return Ok(Record::Open);
        }
        if let Some(RecordId { id, .. }) = &id {
            // Another one than its own is from a setup of 0.2.0 at the same time.
            return Ok(if text(root, "WholeId")? == *id {
                Record::Settled
            } else {
                Record::Doubtful
            });
        }
        let times = (text(root, "WholeAt")?.parse::<u64>(), since.parse::<u64>());
        Ok(match times {
            (Ok(proof), Ok(since)) if proof > since => Record::Settled,
            _ => Record::Open,
        })
    };
    // One proof is enough, whatever cannot be read elsewhere.
    let (own, answer) = (own(), text(other, "Answer"));
    let named = matches!((&answer, &id), (Ok(answer), Some(it)) if *answer == it.id);
    let bound = id.as_ref().is_some_and(|it| it.bound);
    if (named && bound) || matches!(own, Ok(Record::Settled)) {
        return Ok(Record::Settled);
    }
    if matches!(own?, Record::Doubtful) {
        return Ok(Record::Doubtful);
    }
    let answer = answer?;
    let (whole, at) = (text(other, "Whole")?, text(other, "WholeAt")?);
    let about_here = if whole.is_empty() {
        !at.is_empty()
    } else {
        // As long as nothing is proven it is the `Id` of that record.
        whole != text(other, "Id")? && names_it(&whole)?
    };
    let doubt =
        named || answer.starts_with('*') || answer.strip_prefix('?') == Some(&since) || about_here;
    Ok(if doubt {
        Record::Doubtful
    } else {
        Record::Open
    })
}

/// The `Id` of a record, which begins with its `Since`.
pub(super) struct RecordId {
    id: String,
    /// Whether it belongs to this very record. A setup of 0.2.0 that begins again leaves
    /// the one from before, even if its `Since` is the same, but it removes `Whole`: that
    /// is the `Id` until the version is proven, and then `WholeId` is.
    pub(super) bound: bool,
}

pub(super) fn record_id(root: HKEY, key: &str) -> io::Result<Option<RecordId>> {
    let text =
        |name| -> io::Result<String> { Ok(registry_value(root, key, name)?.unwrap_or_default()) };
    let (id, since) = (text("Id")?, text("Since")?);
    let belongs = id
        .strip_prefix(&since)
        .is_some_and(|rest| !since.is_empty() && rest.starts_with('-'));
    if !belongs {
        return Ok(None);
    }
    // What cannot be read binds nothing. The caller reads it too if it matters there.
    let (whole, whole_id) = (text("Whole"), text("WholeId"));
    let is_id = |text: &io::Result<String>| text.as_ref().is_ok_and(|text| *text == id);
    let proven = is_id(&whole_id) && whole.as_ref().is_ok_and(|whole| !whole.is_empty());
    let bound = is_id(&whole) || proven;
    Ok(Some(RecordId { id, bound }))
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
