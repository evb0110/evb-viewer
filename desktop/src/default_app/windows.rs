//! Windows default-app queries via `AssocQueryStringW` and opening Windows Default Apps settings.

use super::{
    MakeDefaultOutcome, Status,
    transfer::{
        ClickResult, DueTypes, FileKind, LiveHandler, ProbeResult, apply_settings_page,
        classify_windows_handler, probe_entries,
    },
};
use crate::version::Identity;
use std::{
    env,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, S_FALSE, S_OK},
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ,
            RegCloseKey, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
        },
    },
    UI::{
        Shell::{ASSOCSTR, ASSOCSTR_EXECUTABLE, ASSOCSTR_PROGID, AssocQueryStringW, ShellExecuteW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

const REGISTERED_APP_NAME: &str = Identity::THIS_BUILD.product_name();
const REGISTERED_APPLICATIONS_KEY: &str = r"Software\RegisteredApplications";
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

pub(super) fn status() -> Status {
    let Ok(current_exe) = env::current_exe() else {
        return Status::Unknown;
    };
    if registered_scope(SCOPES, &current_exe).is_none() {
        return Status::Unknown;
    }
    if is_default(&current_exe, assoc_query_string) {
        Status::Default
    } else {
        Status::NotDefault
    }
}

/// Whether a double click on every file type starts `current_exe`, by what `query` finds for it.
fn is_default(current_exe: &Path, query: impl Fn(ASSOCSTR, &str) -> Option<String>) -> bool {
    FILE_TYPES.iter().all(|&(ext, _)| {
        query(ASSOCSTR_EXECUTABLE, ext)
            .is_some_and(|exe| windows_paths_equal(Path::new(&exe), current_exe))
    })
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
    let Some(scope) = registered_scope(SCOPES, &current_exe) else {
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
    let uri = wide(&format!(
        "ms-settings:defaultapps?{scope}={}",
        REGISTERED_APP_NAME.replace(' ', "%20")
    ));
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

const TAKEOVER_ENTRIES: &[(&str, FileKind)] = &[
    (".pdf", FileKind::Pdf),
    (".djvu", FileKind::Djvu),
    (".djv", FileKind::Djvu),
];

fn next_prog_id(ext: &str) -> &'static str {
    match ext {
        ".pdf" => "EVBViewerNext.pdf",
        ".djvu" => "EVBViewerNext.djvu",
        ".djv" => "EVBViewerNext.djv",
        _ => "",
    }
}

fn read_user_choice(ext: &str) -> Option<String> {
    let latest = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoiceLatest\ProgId"
    );
    let legacy =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice");
    read_reg_string(HKEY_CURRENT_USER, &latest, Some("ProgId"))
        .or_else(|| read_reg_string(HKEY_CURRENT_USER, &legacy, Some("ProgId")))
}

fn probe_ext(ext: &str) -> LiveHandler {
    let prog_id = assoc_query_string(ASSOCSTR_PROGID, ext);
    let user_choice = read_user_choice(ext);
    let exe = assoc_query_string(ASSOCSTR_EXECUTABLE, ext);
    let exe_exists = exe.as_deref().is_some_and(|path| Path::new(path).is_file());
    classify_windows_handler(
        prog_id.as_deref(),
        user_choice.as_deref(),
        exe.as_deref(),
        exe_exists,
        next_prog_id(ext),
    )
}

pub(super) fn probe_takeover(requested: DueTypes) -> Option<ProbeResult> {
    let current_exe = env::current_exe().ok()?;
    registered_scope(SCOPES, &current_exe)?;
    Some(probe_entries(TAKEOVER_ENTRIES, requested, probe_ext))
}

pub(super) fn apply_takeover(due: DueTypes) -> ClickResult {
    apply_settings_page(TAKEOVER_ENTRIES, due, probe_ext, || {
        make_default().map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows_sys::Win32::System::Registry::{
        KEY_ALL_ACCESS, REG_OPTION_VOLATILE, RegCreateKeyExW, RegSetValueExW,
    };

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
}
