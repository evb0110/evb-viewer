//! Windows default-app queries via `AssocQueryStringW`, Store AUMID handling,
//! one-time ProgID transfer from EVB Viewer Next, and opening Windows Default Apps settings.

use super::{
    MakeDefaultOutcome,
    transfer::{
        self, ChoiceOwner, SingleTransfer, TransferOutcome, WindowsExt, WindowsProgIdTarget,
    },
};
use crate::{shell::settings::DefaultFileTypes, version::Identity};
use std::{
    env,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, S_FALSE, S_OK},
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_EXPAND_SZ,
            REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
            RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    UI::{
        Shell::{
            ASSOCSTR, ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, ASSOCSTR_PROGID, AssocQueryStringW,
            SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

pub(super) const ALL_TYPES: DefaultFileTypes = DefaultFileTypes {
    pdf: true,
    djvu: true,
    djvu_multipage: false,
    djv: true,
};
const REGISTERED_APP_NAME: &str = Identity::THIS_BUILD.product_name();
const REGISTERED_APPLICATIONS_KEY: &str = r"Software\RegisteredApplications";
const PREVIOUS_NEXT_EXE_VALUE: &str = "EVBPreviousNextExe";
const PREVIOUS_NEXT_CMD_VALUE: &str = "EVBPreviousNextCommand";
/// EVB Viewer's program IDs are the bare extensions: Electron's installer named
/// them so, and the defaults people chose point at them.
const FILE_TYPES: &[(&str, &str)] = match Identity::THIS_BUILD {
    Identity::Development | Identity::Next => &[
        (".pdf", "EVBViewerNext.pdf"),
        (".djvu", "EVBViewerNext.djvu"),
    ],
    Identity::Stable | Identity::Store => &[(".pdf", "pdf"), (".djvu", "djvu")],
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = wide(subkey);
    let mut hkey: HKEY = null_mut();
    // SAFETY: `subkey_w` is NUL-terminated; `hkey` is closed before returning.
    let opened = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if opened != ERROR_SUCCESS {
        return None;
    }
    let name_w = value_name.map(wide);
    let name_ptr = name_w.as_ref().map_or(null(), |w| w.as_ptr());
    let mut reg_type: u32 = 0;
    let mut bytes: u32 = 0;
    // SAFETY: Query required byte size first with null data buffer.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            null(),
            &mut reg_type,
            null_mut(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) || bytes < 2 {
        unsafe { RegCloseKey(hkey) };
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut read_bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds at least `read_bytes` bytes; `hkey` is closed right after.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            null(),
            &mut reg_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut read_bytes,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let used_units = (read_bytes as usize / 2).min(buf.len());
    Some(from_wide(&buf[..used_units]))
}

fn write_reg_string(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    value: &str,
    options: u32,
) -> Result<(), u32> {
    let mut hkey: HKEY = null_mut();
    // SAFETY: `subkey` wide buffer is NUL-terminated; `hkey` is closed before returning.
    let status = unsafe {
        RegCreateKeyExW(
            root,
            wide(subkey).as_ptr(),
            0,
            null(),
            options,
            KEY_WRITE,
            null(),
            &mut hkey,
            null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status);
    }
    let name_w = value_name.map(wide);
    let data = wide(value);
    // SAFETY: Buffers are NUL-terminated and live across the call; `hkey` is closed right after.
    let status = unsafe {
        RegSetValueExW(
            hkey,
            name_w.as_ref().map_or(null(), |w| w.as_ptr()),
            0,
            REG_SZ,
            data.as_ptr().cast::<u8>(),
            (data.len() * 2) as u32,
        )
    };
    // SAFETY: `hkey` was opened above.
    unsafe { RegCloseKey(hkey) };
    (status == ERROR_SUCCESS).then_some(()).ok_or(status)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Registration {
    Desktop(&'static str),
    Store(String),
}

fn current_aumid() -> Option<String> {
    type GetCurrentAumidFn = unsafe extern "system" fn(*mut u32, *mut u16) -> i32;
    // SAFETY: kernel32 stays loaded for the process lifetime and symbol matches Win32 signature.
    let get_aumid = unsafe {
        let module = GetModuleHandleW(wide("kernel32.dll").as_ptr());
        if module.is_null() {
            return None;
        }
        let proc = GetProcAddress(module, c"GetCurrentApplicationUserModelId".as_ptr().cast())?;
        std::mem::transmute::<unsafe extern "system" fn() -> isize, GetCurrentAumidFn>(proc)
    };
    let mut len: u32 = 0;
    // SAFETY: Sizing query with null output buffer.
    if unsafe { get_aumid(&mut len, null_mut()) } as u32 != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` has capacity `len` UTF-16 code units.
    if unsafe { get_aumid(&mut len, buf.as_mut_ptr()) } as u32 != ERROR_SUCCESS {
        return None;
    }
    let text = from_wide(&buf);
    (!text.is_empty()).then_some(text)
}

fn percent_encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl Registration {
    fn current(current_exe: &Path) -> Option<Self> {
        if Identity::THIS_BUILD == Identity::Store {
            current_aumid().map(Self::Store)
        } else {
            registered_scope(SCOPES, current_exe).map(Self::Desktop)
        }
    }

    fn is_ext_default(
        &self,
        current_exe: &Path,
        ext: &str,
        query: impl Fn(ASSOCSTR, &str) -> Option<String>,
    ) -> bool {
        match self {
            Self::Desktop(_) => query(ASSOCSTR_EXECUTABLE, ext)
                .is_some_and(|exe| windows_paths_equal(Path::new(&exe), current_exe)),
            Self::Store(aumid) => {
                query(ASSOCSTR_APPID, ext).is_some_and(|id| id.eq_ignore_ascii_case(aumid))
            }
        }
    }

    fn settings_uri(&self) -> String {
        match self {
            Self::Desktop(scope) => format!(
                "ms-settings:defaultapps?{scope}={}",
                percent_encode_uri_component(REGISTERED_APP_NAME)
            ),
            Self::Store(aumid) => format!(
                "ms-settings:defaultapps?registeredAUMID={}",
                percent_encode_uri_component(aumid)
            ),
        }
    }
}

fn read_user_choice_prog_id(root: HKEY, ext: &str) -> Option<String> {
    let base = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}");
    [r"UserChoiceLatest\ProgId", "UserChoiceLatest", "UserChoice"]
        .into_iter()
        .find_map(|suffix| {
            read_reg_string(root, &format!(r"{base}\{suffix}"), Some("ProgId"))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

fn next_installed_in_roots(roots: &[HKEY], path_exists: impl Fn(&Path) -> bool) -> bool {
    let (_, pdf_prog_id, _) = WindowsExt::Pdf.info();
    let base = format!(r"Software\Classes\{pdf_prog_id}");
    let command_key = format!(r"{base}\shell\open\command");
    roots.iter().any(|&root| {
        let from_cmd = read_reg_string(root, &command_key, None)
            .and_then(|cmd| split_command(&cmd).map(|(exe, _)| PathBuf::from(exe)));
        let from_prev =
            read_reg_string(root, &base, Some(PREVIOUS_NEXT_EXE_VALUE)).map(PathBuf::from);
        [from_cmd, from_prev]
            .into_iter()
            .flatten()
            .any(|exe| transfer::is_next_executable_path(&exe) && path_exists(&exe))
    })
}

fn next_app_installed() -> bool {
    next_installed_in_roots(&[HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE], |p| p.is_file())
}

fn read_ext_choice(
    reg: &Registration,
    current_exe: &Path,
    ext: WindowsExt,
    read_user_choice: impl Fn(&str) -> Option<String>,
    query_assoc: impl Fn(ASSOCSTR, &str) -> Option<String>,
) -> ChoiceOwner {
    let (dot, next_prog_id, _) = ext.info();
    if reg.is_ext_default(current_exe, dot, &query_assoc) {
        return ChoiceOwner::Stable;
    }
    if let Some(prog_id) = read_user_choice(dot) {
        return if prog_id.eq_ignore_ascii_case(next_prog_id) {
            ChoiceOwner::Next
        } else {
            ChoiceOwner::ExplicitOther
        };
    }
    match query_assoc(ASSOCSTR_PROGID, dot) {
        Some(prog_id) if prog_id.eq_ignore_ascii_case(next_prog_id) => ChoiceOwner::Next,
        Some(_) => ChoiceOwner::ExplicitOther,
        None => ChoiceOwner::Unknown,
    }
}

fn redirect_next_prog_id_in(
    user: HKEY,
    machine: HKEY,
    ext: WindowsExt,
    stable_exe: &Path,
    options: u32,
    path_exists: impl Fn(&Path) -> bool,
) -> Result<SingleTransfer, u32> {
    let (_, prog_id, friendly) = ext.info();
    let base = format!(r"Software\Classes\{prog_id}");
    let cmd_key = format!(r"{base}\shell\open\command");
    let hkcu_cmd = read_reg_string(user, &cmd_key, None);
    let hklm_cmd = read_reg_string(machine, &cmd_key, None);
    let previous_hkcu_next = match transfer::decide_windows_progid_redirect(
        hkcu_cmd.as_deref(),
        hklm_cmd.as_deref(),
        stable_exe,
        split_command,
        windows_paths_equal,
        path_exists,
    ) {
        WindowsProgIdTarget::KeepExisting => return Ok(SingleTransfer::SettledNoChange),
        WindowsProgIdTarget::Redirect { previous_hkcu_next } => previous_hkcu_next,
    };
    if let Some((prev_exe, prev_cmd)) = previous_hkcu_next {
        write_reg_string(
            user,
            &base,
            Some(PREVIOUS_NEXT_EXE_VALUE),
            &prev_exe,
            options,
        )?;
        write_reg_string(
            user,
            &base,
            Some(PREVIOUS_NEXT_CMD_VALUE),
            &prev_cmd,
            options,
        )?;
    }
    let exe =
        evb_updater::windows::plain_form(stable_exe).unwrap_or_else(|_| stable_exe.to_path_buf());
    let exe = exe.to_string_lossy();
    let (app_key, icon_key) = (
        format!(r"{base}\Application"),
        format!(r"{base}\DefaultIcon"),
    );
    let (icon, command) = (format!("{exe},0"), format!("\"{exe}\" \"%1\""));
    for (subkey, name, val) in [
        (&base, None, friendly),
        (&base, Some("FriendlyAppName"), REGISTERED_APP_NAME),
        (&app_key, Some("ApplicationName"), REGISTERED_APP_NAME),
        (&icon_key, None, icon.as_str()),
        (&cmd_key, None, command.as_str()),
    ] {
        write_reg_string(user, subkey, name, val, options)?;
    }
    Ok(SingleTransfer::Transferred)
}

fn notify_assoc_changed() {
    // SAFETY: Standard Shell notification with null item pointers.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

/// The program of a shell command and everything after it.
fn split_command(command: &str) -> Option<(&str, &str)> {
    let trimmed = command.trim_start();
    let (exe, arguments) = match trimmed.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?,
        None => trimmed
            .split_once(char::is_whitespace)
            .unwrap_or((trimmed, "")),
    };
    (!exe.is_empty()).then_some((exe, arguments.trim()))
}

fn normalize_windows_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('/', "\\");
    stripped.to_ascii_lowercase()
}

fn windows_paths_equal(a: &Path, b: &Path) -> bool {
    normalize_windows_path(a) == normalize_windows_path(b)
}

/// The two places a setup can register the app in, each with the name Windows
/// Settings knows it by: for this account only, or for the whole computer.
const SCOPES: [(HKEY, &str); 2] = [
    (HKEY_CURRENT_USER, "registeredAppUser"),
    (HKEY_LOCAL_MACHINE, "registeredAppMachine"),
];

/// The scope whose registration opens `current_exe`. Another copy may be
/// registered in the other one, so both values must come from the same place.
fn registered_scope<S>(
    scopes: impl IntoIterator<Item = (HKEY, S)>,
    current_exe: &Path,
) -> Option<S> {
    let command_key = format!(r"Software\Classes\{}\shell\open\command", FILE_TYPES[0].1);
    scopes.into_iter().find_map(|(root, scope)| {
        read_reg_string(root, REGISTERED_APPLICATIONS_KEY, Some(REGISTERED_APP_NAME))?;
        let command = read_reg_string(root, &command_key, None)?;
        let (exe, _) = split_command(&command)?;
        windows_paths_equal(Path::new(exe), current_exe).then_some(scope)
    })
}

/// The Explorer command on pictures. Electron's setup wrote it for the account
/// that ran it, without `--combine`, even when it installed for everyone.
const COMBINE_KEY: &str =
    r"Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf";
/// What the setup of this app puts after the program.
const COMBINE_ARGUMENTS: &str = r#"--combine "%1""#;

/// An all-users update replaces the old command only for the account that
/// confirms it. In every other account the old one hides the new one, so each
/// account removes its own.
pub(super) fn remove_old_combine_command() {
    let Ok(current_exe) = env::current_exe() else {
        return;
    };
    match remove_hiding_combine(HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, &current_exe) {
        Ok(false) => {}
        Ok(true) => crate::app_log::info("removed the old Combine command of this account"),
        Err(code) => crate::app_log::warn(&format!(
            "cannot remove the old Combine command of this account (code {code})"
        )),
    }
}

/// Whether the command below `user` was removed. It goes only if it starts
/// `current_exe` the old way and the one below `machine` starts it the new way.
fn remove_hiding_combine(user: HKEY, machine: HKEY, current_exe: &Path) -> Result<bool, u32> {
    let command_key = format!(r"{COMBINE_KEY}\command");
    let arguments = |root| {
        let command = read_reg_string(root, &command_key, None)?;
        let (exe, arguments) = split_command(&command)?;
        windows_paths_equal(Path::new(exe), current_exe).then(|| arguments.to_owned())
    };
    let old = arguments(user).is_some_and(|arguments| !arguments.contains("--combine"));
    if !old || arguments(machine).as_deref() != Some(COMBINE_ARGUMENTS) {
        return Ok(false);
    }
    // SAFETY: The name is NUL-terminated and outlives the call.
    match unsafe { RegDeleteTreeW(user, wide(COMBINE_KEY).as_ptr()) } {
        ERROR_SUCCESS => Ok(true),
        code => Err(code),
    }
}

fn assoc_query_string(assoc_str: ASSOCSTR, ext: &str) -> Option<String> {
    let ext_w = wide(ext);
    let mut len: u32 = 0;
    // SAFETY: Sizing query with null output buffer and NUL-terminated extension.
    let hr =
        unsafe { AssocQueryStringW(0, assoc_str, ext_w.as_ptr(), null(), null_mut(), &mut len) };
    if (hr != S_OK && hr != S_FALSE) || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` has capacity `len` UTF-16 code units.
    let hr = unsafe {
        AssocQueryStringW(
            0,
            assoc_str,
            ext_w.as_ptr(),
            null(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if hr != S_OK {
        return None;
    }
    let text = from_wide(&buf);
    (!text.is_empty()).then_some(text)
}

pub(super) fn status() -> Option<DefaultFileTypes> {
    let current_exe = env::current_exe().ok()?;
    let reg = Registration::current(&current_exe)?;
    let owns = |ext| reg.is_ext_default(&current_exe, ext, assoc_query_string);
    Some(DefaultFileTypes {
        pdf: owns(".pdf"),
        djvu: owns(".djvu"),
        djvu_multipage: false,
        djv: owns(".djv"),
    })
}

/// Whether a double click on every file type starts `current_exe`, by what `query` finds for it.
#[cfg(test)]
fn is_default(current_exe: &Path, query: impl Fn(ASSOCSTR, &str) -> Option<String>) -> bool {
    let reg = Registration::Desktop("registeredAppUser");
    FILE_TYPES
        .iter()
        .all(|&(ext, _)| reg.is_ext_default(current_exe, ext, &query))
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balanced with the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn make_default() -> Result<MakeDefaultOutcome, String> {
    let Ok(current_exe) = env::current_exe() else {
        return Err("cannot determine current executable".to_owned());
    };
    let Some(reg) = Registration::current(&current_exe) else {
        return Err(format!(
            "{REGISTERED_APP_NAME} is not registered in Windows Default Apps"
        ));
    };
    // SAFETY: Initializing STA COM on this worker thread for the Shell protocol handler.
    let com_hr = unsafe {
        CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let _com = ComGuard(com_hr >= 0);

    let verb = wide("open");
    let uri = wide(&reg.settings_uri());
    // SAFETY: Both strings are NUL-terminated and live through the ShellExecuteW call.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            uri.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code <= 32 {
        return Err(format!(
            "ShellExecuteW could not open Windows Default Apps (code {code})"
        ));
    }
    Ok(MakeDefaultOutcome::Done)
}

pub(super) fn set_default_for_transfer(
    _due: DefaultFileTypes,
) -> Result<MakeDefaultOutcome, String> {
    make_default()
}

fn run_transfer_for_reg(
    reg: &Registration,
    exe: &Path,
    settled: DefaultFileTypes,
) -> TransferOutcome {
    let outcome = transfer::run_windows_transfer(
        matches!(reg, Registration::Desktop(_)),
        settled,
        |ext| {
            read_ext_choice(
                reg,
                exe,
                ext,
                |dot| read_user_choice_prog_id(HKEY_CURRENT_USER, dot),
                assoc_query_string,
            )
        },
        |ext| {
            redirect_next_prog_id_in(
                HKEY_CURRENT_USER,
                HKEY_LOCAL_MACHINE,
                ext,
                exe,
                REG_OPTION_NON_VOLATILE,
                |p| p.is_file(),
            )
            .unwrap_or_else(|code| {
                crate::app_log::warn(&format!("cannot redirect {}: error {code}", ext.info().1));
                SingleTransfer::RetryLater
            })
        },
    );
    if outcome.changed {
        notify_assoc_changed();
    }
    outcome
}

pub(super) fn transfer_from_next(
    has_receipt: bool,
    next_exists: bool,
    settled: DefaultFileTypes,
    _next_observed: DefaultFileTypes,
) -> TransferOutcome {
    let next_installed = next_app_installed();
    if !has_receipt && (next_installed || next_exists) {
        return TransferOutcome::default();
    }
    let Ok(exe) = env::current_exe() else {
        return TransferOutcome::default();
    };
    let Some(reg) = Registration::current(&exe) else {
        return TransferOutcome::default();
    };
    let outcome = run_transfer_for_reg(&reg, &exe, settled);
    if has_receipt || outcome.changed || outcome.offer.any() {
        outcome
    } else {
        TransferOutcome::default()
    }
}

/// On Windows Store, offers once when Next is gone and `UserChoice` still points at `EVBViewerNext.*`.
pub(super) fn store_removed_next_transfer(settled: DefaultFileTypes) -> TransferOutcome {
    if next_app_installed() {
        return TransferOutcome::default();
    }
    let Ok(exe) = env::current_exe() else {
        return TransferOutcome::default();
    };
    let Some(reg @ Registration::Store(_)) = Registration::current(&exe) else {
        return TransferOutcome::default();
    };
    let outcome = run_transfer_for_reg(&reg, &exe, settled);
    if outcome.offer.any() {
        outcome
    } else {
        TransferOutcome::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows_sys::Win32::System::Registry::{KEY_ALL_ACCESS, REG_OPTION_VOLATILE};

    /// Stands in for one of the two registry roots.
    struct Scratch(HKEY, Vec<u16>);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = format!(r"Software\EvbDefaultAppTest-{}-{name}", std::process::id());
            Self(create(HKEY_CURRENT_USER, &path), wide(&path))
        }

        fn register(&self, exe: &str) {
            set(
                self.0,
                REGISTERED_APPLICATIONS_KEY,
                REGISTERED_APP_NAME,
                "Capabilities",
            );
            let key = format!(r"Software\Classes\{}\shell\open\command", FILE_TYPES[0].1);
            set(self.0, &key, "", &format!("\"{exe}\" \"%1\""));
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // SAFETY: The key is ours and its name is NUL-terminated.
            unsafe {
                RegCloseKey(self.0);
                RegDeleteTreeW(HKEY_CURRENT_USER, self.1.as_ptr());
            }
        }
    }

    fn create(root: HKEY, path: &str) -> HKEY {
        let mut key: HKEY = null_mut();
        // SAFETY: The name is NUL-terminated and `key` outlives the call.
        let status = unsafe {
            RegCreateKeyExW(
                root,
                wide(path).as_ptr(),
                0,
                null(),
                REG_OPTION_VOLATILE,
                KEY_ALL_ACCESS,
                null(),
                &mut key,
                null_mut(),
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        key
    }

    fn set(root: HKEY, path: &str, name: &str, text: &str) {
        let key = create(root, path);
        let data = wide(text);
        // SAFETY: Both buffers are NUL-terminated and outlive the call.
        let status = unsafe {
            let bytes = data.len() as u32 * 2;
            RegSetValueExW(
                key,
                wide(name).as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                bytes,
            )
        };
        // SAFETY: `create` opened the key.
        unsafe { RegCloseKey(key) };
        assert_eq!(status, ERROR_SUCCESS);
    }

    #[test]
    fn settings_open_for_the_scope_that_registered_this_copy() {
        let own = r"C:\Program Files\EVB Viewer\EVB Viewer.exe";
        let other = r"C:\Users\example\AppData\Local\Programs\EVB Viewer\EVB Viewer.exe";
        for (name, user, machine, expected) in [
            ("neither", None, None, None),
            ("user", Some(own), None, Some("user")),
            ("machine", None, Some(own), Some("machine")),
            ("older-user-copy", Some(other), Some(own), Some("machine")),
            ("portable", Some(other), Some(other), None),
        ] {
            let scopes = ["user", "machine"].map(|scope| Scratch::new(&format!("{name}-{scope}")));
            for (scope, exe) in scopes.iter().zip([user, machine]) {
                if let Some(exe) = exe {
                    scope.register(exe);
                }
            }
            let found = registered_scope(
                [(scopes[0].0, "user"), (scopes[1].0, "machine")],
                Path::new(own),
            );
            assert_eq!(found, expected, "{name}");
        }
    }

    /// 0.1.637 for one account and this app for everyone use one program ID, and Windows starts the
    /// account's copy.
    #[test]
    fn an_older_copy_with_the_same_program_id_is_not_this_app() {
        let own = r"C:\Program Files\EVB Viewer\EVB Viewer.exe";
        let older = r"C:\Users\example\AppData\Local\Programs\EVB Viewer\EVB Viewer.exe";
        let starts = |exe: Option<&str>| {
            is_default(Path::new(own), |what, ext| {
                if what == ASSOCSTR_EXECUTABLE {
                    return exe.map(str::to_owned);
                }
                let file_type = FILE_TYPES.iter().find(|(known, _)| *known == ext);
                file_type.map(|(_, id)| (*id).to_owned())
            })
        };
        assert!(starts(Some(own)));
        assert!(!starts(Some(older)));
        assert!(!starts(None));
    }

    fn short_path(path: &Path) -> String {
        let path = wide(&path.to_string_lossy());
        let mut buf = [0; 1024];
        // SAFETY: The name is NUL-terminated and the size is the buffer's.
        let length = unsafe { GetShortPathNameW(path.as_ptr(), buf.as_mut_ptr(), 1024) };
        assert!((1..1024).contains(&length));
        from_wide(&buf)
    }

    #[test]
    fn only_the_old_combine_command_that_hides_the_new_one_goes() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("EVB Viewer for everyone");
        std::fs::create_dir(&folder).unwrap();
        let exe = folder.join("EVB Viewer.exe");
        let other = folder.join("Another program.exe");
        for file in [&exe, &other] {
            std::fs::write(file, "").unwrap();
        }
        let old = |exe: &str| Some(format!(r#""{exe}" %*"#));
        let new = |exe: &str| Some(format!(r#""{exe}" --combine "%1""#));
        let own = exe.to_str().unwrap();
        let other = other.to_str().unwrap();
        for (name, user, machine, removed) in [
            ("old", old(own), new(own), true),
            ("other-case", old(&own.to_uppercase()), new(own), true),
            ("short-names", old(&short_path(&exe)), new(own), true),
            (
                "machine-short",
                old(own),
                new(&short_path(&exe).to_lowercase()),
                true,
            ),
            ("new-in-account", new(own), new(own), false),
            ("another-program", old(other), new(own), false),
            ("only-account", old(own), None, false),
            ("machine-another", old(own), new(other), false),
            ("machine-old", old(own), old(own), false),
            ("unreadable", Some("\"".to_owned()), new(own), false),
            ("nothing", None, new(own), false),
        ] {
            let scopes = ["user", "machine"].map(|scope| Scratch::new(&format!("{name}-{scope}")));
            let key = format!(r"{COMBINE_KEY}\command");
            for (scope, command) in scopes.iter().zip([&user, &machine]) {
                set(scope.0, &format!(r"{COMBINE_KEY}.neighbour"), "", "stays");
                if let Some(command) = command {
                    set(scope.0, COMBINE_KEY, "MultiSelectModel", "Player");
                    set(scope.0, &key, "", command);
                }
            }
            let [account, everyone] = scopes.each_ref().map(|scope| scope.0);
            assert_eq!(
                remove_hiding_combine(account, everyone, &exe),
                Ok(removed),
                "{name}"
            );
            let left = |root| read_reg_string(root, &key, None);
            assert_eq!(left(account), user.filter(|_| !removed), "{name}");
            assert_eq!(left(everyone), machine, "{name}");
            let model = read_reg_string(account, COMBINE_KEY, Some("MultiSelectModel"));
            assert_eq!(model.is_some(), left(account).is_some(), "{name}");
            for root in [account, everyone] {
                let neighbour = format!(r"{COMBINE_KEY}.neighbour");
                assert!(read_reg_string(root, &neighbour, None).is_some(), "{name}");
            }
        }
    }

    #[test]
    fn splits_quoted_and_unquoted_windows_commands() {
        assert_eq!(
            split_command(
                r#""C:\Users\example\AppData\Local\Programs\EVB Viewer Next\evb-viewer-next.exe" "%1""#
            ),
            Some((
                r"C:\Users\example\AppData\Local\Programs\EVB Viewer Next\evb-viewer-next.exe",
                r#""%1""#
            ))
        );
        assert_eq!(
            split_command(r"C:\work\evb-viewer-next.exe %1"),
            Some((r"C:\work\evb-viewer-next.exe", "%1"))
        );
        assert_eq!(split_command(r#""C:\cut"#), None);
    }

    #[test]
    fn redirect_saves_hkcu_next_command_and_never_overwrites_other_existing_install() {
        let dir = tempfile::tempdir().unwrap();
        let (stable_exe, other_exe, next_exe) = (
            dir.path().join("EVB Viewer.exe"),
            dir.path().join("EVB Viewer AllUsers.exe"),
            dir.path().join("evb-viewer-next.exe"),
        );
        for f in [&stable_exe, &other_exe, &next_exe] {
            std::fs::write(f, "").unwrap();
        }
        let next_cmd = format!(r#""{}" "%1""#, next_exe.display());
        let other_cmd = format!(r#""{}" "%1""#, other_exe.display());
        let (user, machine) = (Scratch::new("redir-u"), Scratch::new("redir-m"));
        let redir = |ext| {
            redirect_next_prog_id_in(
                user.0,
                machine.0,
                ext,
                &stable_exe,
                REG_OPTION_VOLATILE,
                |p| p.is_file(),
            )
        };

        let pdf_base = r"Software\Classes\EVBViewerNext.pdf";
        let pdf_cmd = format!(r"{pdf_base}\shell\open\command");
        set(user.0, &pdf_cmd, "", &next_cmd);
        assert_eq!(redir(WindowsExt::Pdf), Ok(SingleTransfer::Transferred));
        assert_eq!(
            read_reg_string(user.0, pdf_base, Some(PREVIOUS_NEXT_EXE_VALUE)).as_deref(),
            next_exe.to_str()
        );
        assert_eq!(
            read_reg_string(user.0, pdf_base, Some(PREVIOUS_NEXT_CMD_VALUE)).as_deref(),
            Some(next_cmd.as_str())
        );
        let expected_exe =
            evb_updater::windows::plain_form(&stable_exe).unwrap_or_else(|_| stable_exe.clone());
        assert_eq!(
            read_reg_string(user.0, &pdf_cmd, None).as_deref(),
            Some(format!(r#""{}" "%1""#, expected_exe.display()).as_str())
        );
        assert_eq!(redir(WindowsExt::Pdf), Ok(SingleTransfer::SettledNoChange));

        let djvu_cmd = r"Software\Classes\EVBViewerNext.djvu\shell\open\command";
        set(user.0, djvu_cmd, "", &other_cmd);
        assert_eq!(redir(WindowsExt::DjVu), Ok(SingleTransfer::SettledNoChange));
        assert_eq!(
            read_reg_string(user.0, djvu_cmd, None).as_deref(),
            Some(other_cmd.as_str())
        );

        let djv_base = r"Software\Classes\EVBViewerNext.djv";
        let djv_cmd = format!(r"{djv_base}\shell\open\command");
        set(machine.0, &djv_cmd, "", &next_cmd);
        assert_eq!(redir(WindowsExt::Djv), Ok(SingleTransfer::Transferred));
        assert_eq!(
            read_reg_string(user.0, djv_base, Some(PREVIOUS_NEXT_EXE_VALUE)),
            None
        );
        assert_eq!(
            read_reg_string(machine.0, &djv_cmd, None).as_deref(),
            Some(next_cmd.as_str())
        );
    }

    #[test]
    fn store_registration_checks_aumid_and_builds_registered_aumid_uri() {
        let reg = Registration::Store("EvbViewer_12345!App".to_owned());
        assert_eq!(
            reg.settings_uri(),
            "ms-settings:defaultapps?registeredAUMID=EvbViewer_12345%21App"
        );
        assert!(
            reg.is_ext_default(Path::new(r"C:\app\EVB Viewer.exe"), ".pdf", |what, _| {
                (what == ASSOCSTR_APPID).then(|| "evbviewer_12345!app".to_owned())
            })
        );
    }
}
