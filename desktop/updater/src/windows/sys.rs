//! Win32 mechanisms for the update launcher: process waits by handle,
//! process enumeration, share-mode locks, Authenticode and process start.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES, ERROR_SHARING_VIOLATION,
    HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LocalFree, UNICODE_STRING, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Cryptography::{
    CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_COMMON_NAME,
};
use windows_sys::Win32::Security::WinTrust::{
    CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WinVerifyTrust,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JobObjectBasicAccountingInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, GetCurrentProcess, GetCurrentProcessId,
    GetExitCodeProcess, OpenProcess, OpenProcessToken, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, ResumeThread, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SetForegroundWindow, WM_CLOSE,
};
use windows_sys::core::BOOL;

use super::{AppExit, InstallerExit, Platform, Scope, Timeouts, installation_image, open_image};
use crate::Blocked;

pub struct WindowsPlatform;

pub(super) fn sharing_violation(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_LOCK_VIOLATION as i32
    )
}

fn owned(handle: HANDLE) -> Option<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        None
    } else {
        // SAFETY: a valid handle this process just opened and owns.
        Some(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn image_path(process: &OwnedHandle) -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer and its length describe writable memory.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..length as usize],
    )))
}

/// Id and executable name of every process but this one.
fn processes() -> io::Result<Vec<(u32, String)>> {
    // SAFETY: snapshot of all processes; INVALID_HANDLE_VALUE on failure.
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
        .ok_or_else(io::Error::last_os_error)?;
    // SAFETY: no arguments.
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: `entry` is initialised with its size, as both calls require.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    loop {
        if entry.th32ProcessID != own_pid && entry.th32ProcessID != 0 {
            let name = entry.szExeFile;
            let length = name.iter().position(|unit| *unit == 0);
            let name = String::from_utf16_lossy(&name[..length.unwrap_or(name.len())]);
            found.push((entry.th32ProcessID, name));
        }
        // SAFETY: as above.
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(found)
            } else {
                Err(error)
            };
        }
    }
}

/// Whether an app of this name runs, in any folder. Its MCP proxies do not count.
pub(super) fn is_running(executable: &str) -> io::Result<bool> {
    Ok(!apps(executable)?.is_empty())
}

/// The processes that [`is_running`] counts.
fn apps(executable: &str) -> io::Result<Vec<u32>> {
    let mut found = processes()?;
    found.retain(|(pid, name)| {
        name.eq_ignore_ascii_case(executable)
            && !open_process(*pid, PROCESS_QUERY_LIMITED_INFORMATION)
                .is_some_and(|process| runs_proxy(&process))
    });
    Ok(found.into_iter().map(|(pid, _)| pid).collect())
}

/// The visible windows of an app of this name, without the dialogs they own.
pub(super) fn windows_of(executable: &str) -> io::Result<Vec<HWND>> {
    unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector below, which outlives the enumeration.
        unsafe { (*(found as *mut Vec<HWND>)).push(window) };
        1
    }
    let apps = apps(executable)?;
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: the callback gets a valid pointer to `windows`.
    if unsafe { EnumWindows(Some(collect), &raw mut windows as LPARAM) } == 0 {
        return Err(io::Error::last_os_error());
    }
    windows.retain(|&window| {
        let mut pid = 0;
        // SAFETY: plain queries. A window that is gone by now gives zeros.
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            apps.contains(&pid)
                && IsWindowVisible(window) != 0
                && GetWindow(window, GW_OWNER).is_null()
        }
    });
    Ok(windows)
}

/// Brings the window to the front, where its questions are seen, and closes it as its
/// close button does.
pub(super) fn close_window(window: HWND) -> io::Result<()> {
    // SAFETY: plain requests. The first can be refused without harm.
    unsafe {
        SetForegroundWindow(window);
        if PostMessageW(window, WM_CLOSE, 0, 0) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: plain handle request; null on failure.
    owned(unsafe { OpenProcess(access, 0, pid) })
}

/// The processes of `app_exe`. One that cannot be opened is not known to be.
fn processes_of(app_exe: &Path) -> io::Result<Vec<(u32, OwnedHandle)>> {
    let name = app_exe.file_name().unwrap_or_default();
    let mut found = Vec::new();
    for (pid, image) in processes()? {
        if name.eq_ignore_ascii_case(&image)
            && let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)
            && image_path(&process).is_ok_and(|image| same_file(&image, app_exe))
        {
            found.push((pid, process));
        }
    }
    Ok(found)
}

/// Whether the command line is that of an MCP proxy. No, if it cannot be read.
fn runs_proxy(process: &OwnedHandle) -> bool {
    let Some(arguments) = command_line(process).and_then(|line| split_arguments(&line)) else {
        return false;
    };
    let arguments: Vec<&OsStr> = arguments.iter().skip(1).map(OsString::as_os_str).collect();
    crate::mcp_proxy::is_invocation(&arguments)
}

/// NUL-terminated.
fn command_line(process: &OwnedHandle) -> Option<Vec<u16>> {
    // A command line has at most 32767 characters. Aligned for the structure.
    let mut buffer = vec![0u64; 9 * 1024];
    let mut length = 0;
    // SAFETY: the buffer is writable and has the stated size.
    let status = unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            ProcessCommandLineInformation,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * size_of::<u64>()) as u32,
            &mut length,
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: the call wrote this structure at the start of the buffer, and its
    // text into the same buffer, which outlives the copy.
    let text = unsafe {
        let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(text.Buffer, usize::from(text.Length) / 2)
    };
    Some(text.iter().copied().chain([0]).collect())
}

fn split_arguments(line: &[u16]) -> Option<Vec<OsString>> {
    if line.first().is_none_or(|&unit| unit == 0) {
        return None;
    }
    let mut count = 0;
    // SAFETY: `line` ends with NUL. The result is freed below.
    let arguments = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if arguments.is_null() {
        return None;
    }
    let read = |index| {
        // SAFETY: the system returned `count` NUL-terminated strings.
        unsafe {
            let start = *arguments.add(index);
            let length = (0..).take_while(|&at| *start.add(at) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(start, length))
        }
    };
    let found = (0..count as usize).map(read).collect();
    // SAFETY: CommandLineToArgvW allocated it, and nothing refers to it now.
    unsafe { LocalFree(arguments.cast()) };
    Some(found)
}

/// Whether the process belongs to the user of this one.
fn is_ours(process: &OwnedHandle) -> bool {
    fn user(process: HANDLE) -> Option<Vec<u64>> {
        let mut token = std::ptr::null_mut();
        // SAFETY: a live process handle and a writable place for the token.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let token = owned(token)?;
        // More than TOKEN_USER with the longest SID, and aligned for it.
        let mut buffer = vec![0u64; 32];
        let mut length = 0;
        // SAFETY: the buffer is writable and has the stated size.
        let read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * size_of::<u64>()) as u32,
                &mut length,
            )
        };
        (read != 0).then_some(buffer)
    }
    // SAFETY: the pseudo handle of this process needs no closing.
    let own = user(unsafe { GetCurrentProcess() });
    match (user(process.as_raw_handle()), own) {
        // SAFETY: both buffers hold a TOKEN_USER whose SID lies in the same buffer.
        (Some(theirs), Some(own)) => unsafe {
            EqualSid(
                (*theirs.as_ptr().cast::<TOKEN_USER>()).User.Sid,
                (*own.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            ) != 0
        },
        _ => false,
    }
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Valid Authenticode signature, full-chain revocation checked, signer common
/// name equal to `publisher`. Verifies the already open, write-denied handle.
fn verify_authenticode(file: &File, path: &Path, publisher: &str) -> Result<(), String> {
    let path = wide(path);
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: file.as_raw_handle(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    data.Anonymous.pFile = &mut file_info;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `data` points at `file_info` and `path`, which outlive both calls.
    let status = unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            (&raw mut data).cast::<c_void>(),
        )
    };
    let result = if status != 0 {
        Err(format!(
            "Authenticode verification failed (0x{:08x})",
            status as u32
        ))
    } else {
        // SAFETY: the state data stays valid until WTD_STATEACTION_CLOSE below.
        unsafe { signer_common_name(data.hWVTStateData) }.and_then(|name| {
            if name == publisher {
                Ok(())
            } else {
                Err("signed by a different publisher".to_owned())
            }
        })
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: releases the state opened by the verify call.
    unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            (&raw mut data).cast::<c_void>(),
        )
    };
    result
}

// windows-sys exposes CRYPT_PROVIDER_DATA only with the optional catalog
// and SIP features. We only pass this opaque pointer between WinTrust calls.
#[link(name = "wintrust")]
unsafe extern "system" {
    fn WTHelperProvDataFromStateData(state: HANDLE) -> *mut c_void;
    fn WTHelperGetProvSignerFromChain(
        provider: *mut c_void,
        signer: u32,
        countersigner: i32,
        counter_index: u32,
    ) -> *mut CRYPT_PROVIDER_SGNR;
}

/// # Safety
/// `state` must be live WinVerifyTrust state data.
unsafe fn signer_common_name(state: HANDLE) -> Result<String, String> {
    let missing = || "no signer certificate".to_owned();
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        return Err(missing());
    }
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) };
    if signer.is_null()
        || unsafe { (*signer).csCertChain } == 0
        || unsafe { (*signer).pasCertChain }.is_null()
    {
        return Err(missing());
    }
    let certificate = unsafe { (*(*signer).pasCertChain).pCert };
    if certificate.is_null() {
        return Err(missing());
    }
    let oid = szOID_COMMON_NAME.cast::<c_void>();
    let length = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_ATTR_TYPE,
            0,
            oid,
            std::ptr::null_mut(),
            0,
        )
    };
    let mut buffer = vec![0u16; length as usize];
    let written = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_ATTR_TYPE,
            0,
            oid,
            buffer.as_mut_ptr(),
            length,
        )
    };
    // `written` counts the terminating NUL; 1 means no common name.
    if written <= 1 || written != length {
        return Err("signer certificate has no common name".to_owned());
    }
    String::from_utf16(&buffer[..written as usize - 1])
        .map_err(|_| "signer common name is not valid UTF-16".to_owned())
}

// Original launch/wait path if creating the optional job fails.
fn run_untracked(
    installer: &Path,
    args: &[String; 4],
    timeout: Duration,
) -> io::Result<InstallerExit> {
    let [updated, scope, silent, directory] = args;
    let mut command = Command::new(installer);
    if let Some(folder) = installer.parent() {
        command.current_dir(folder);
    }
    let mut child = command
        .arg(updated)
        .arg(scope)
        .arg(silent)
        .raw_arg(directory)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: the child owns this live process handle until return.
    if unsafe { WaitForSingleObject(child.as_raw_handle(), millis) } != WAIT_OBJECT_0 {
        return Ok(InstallerExit::TimedOut);
    }
    Ok(match child.try_wait() {
        Ok(Some(status)) => {
            InstallerExit::UntrackedCode(status.code().map_or(-1, |code| i64::from(code as u32)))
        }
        _ => InstallerExit::TimedOut,
    })
}

impl Platform for WindowsPlatform {
    fn wait_for_app_exit(
        &self,
        pid: u32,
        app_exe: &Path,
        timeout: Duration,
    ) -> io::Result<AppExit> {
        // SAFETY: plain handle request; null on failure.
        let raw = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        let Some(process) = owned(raw) else {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(AppExit::NotRunning)
            } else {
                Err(error)
            };
        };
        // A reused id belongs to another program: do not wait on it.
        match image_path(&process) {
            Ok(image) if !same_file(&image, app_exe) => return Ok(AppExit::NotRunning),
            _ => {}
        }
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: `process` is a live handle with SYNCHRONIZE access.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), millis) } {
            WAIT_OBJECT_0 => Ok(AppExit::Exited),
            WAIT_TIMEOUT => Ok(AppExit::StillRunning),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn processes_inside(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let dir = dir
            .to_str()
            .ok_or_else(|| io::Error::other("installation directory is not valid Unicode"))?;
        let mut found = Vec::new();
        for (pid, _) in processes()? {
            // SAFETY: query-only handle; null when the process is gone or protected.
            let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if let Some(image) = owned(raw)
                .and_then(|process| image_path(&process).ok())
                .and_then(|image| installation_image(image, dir))
            {
                found.push(image);
            }
        }
        Ok(found)
    }

    fn app_runs(&self, app_exe: &Path) -> io::Result<bool> {
        Ok(processes_of(app_exe)?
            .iter()
            .any(|(_, process)| !runs_proxy(process)))
    }

    fn end_proxies(&self, app_exe: &Path, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let Ok(running) = processes_of(app_exe) else {
            return;
        };
        if !running.iter().all(|(_, process)| runs_proxy(process)) {
            return;
        }
        let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        // `running` keeps its handles open, so no id of them is used again.
        let ending: Vec<OwnedHandle> = running
            .iter()
            .filter_map(|(pid, _)| open_process(*pid, access).filter(is_ours))
            // SAFETY: a live handle with the right to end the process.
            .filter(|process| unsafe { TerminateProcess(process.as_raw_handle(), 0) } != 0)
            .collect();
        for process in ending {
            let left = deadline.saturating_duration_since(Instant::now());
            let millis = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: a live handle with SYNCHRONIZE access.
            unsafe { WaitForSingleObject(process.as_raw_handle(), millis) };
        }
    }

    fn is_locked(&self, path: &Path) -> io::Result<bool> {
        let mut exclusive = OpenOptions::new();
        exclusive.read(true).share_mode(0);
        let opened = match exclusive.clone().write(true).open(path) {
            // The launcher has no administrator rights, so it cannot write to
            // an installation for all users. Reading alone still finds every
            // open handle; setup asks for the rights it needs.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => exclusive.open(path),
            opened => opened,
        };
        match opened {
            Ok(_) => Ok(false),
            Err(error) if sharing_violation(&error) => Ok(true),
            Err(error) => Err(error),
        }
    }

    fn verify_publisher(&self, path: &Path, publisher: &str) -> Result<(), String> {
        // Readers, including the loader and the NSIS stub, may share; writers,
        // renames and deletion are refused while this handle is open.
        let file =
            open_image(path).map_err(|error| format!("opening {}: {error}", path.display()))?;
        verify_authenticode(&file, path, publisher)
    }

    fn scope(&self, install_dir: &Path) -> Result<Scope, Blocked> {
        super::rights::scope(install_dir)
    }

    fn run_installer(
        &self,
        installer: &Path,
        args: &[String; 4],
        _install_dir: &Path,
        timeouts: Timeouts,
    ) -> io::Result<InstallerExit> {
        // No kill-on-close or breakaway flags: closing the job must not stop
        // setup, and no child may escape a successfully assigned tree.
        // SAFETY: null attributes/name create a private unnamed job.
        let Some(job) = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })
        else {
            return run_untracked(installer, args, timeouts.installer);
        };
        let application: Vec<u16> = installer.as_os_str().encode_wide().chain([0]).collect();
        let [updated, scope, silent, directory] = args;
        // Same command line as before: /D= last and unquoted.
        let mut command: Vec<u16> = std::iter::once(b'"' as u16)
            .chain(installer.as_os_str().encode_wide())
            .chain(format!("\" {updated} {scope} {silent} {directory}").encode_utf16())
            .chain([0])
            .collect();
        // Not the folder this process was started in, which setup would hold and
        // which an older app names in the `\\?\` form.
        let folder: Option<Vec<u16>> = installer
            .parent()
            .map(|dir| dir.as_os_str().encode_wide().chain([0]).collect());
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut information = PROCESS_INFORMATION::default();
        // SAFETY: NUL-terminated UTF-16 strings live through the call; the
        // writable command line and output structure are correctly sized.
        if unsafe {
            CreateProcessW(
                application.as_ptr(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                std::ptr::null(),
                folder.as_ref().map_or(std::ptr::null(), |dir| dir.as_ptr()),
                &startup,
                &mut information,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let process = owned(information.hProcess).expect("CreateProcessW process handle");
        let thread = owned(information.hThread).expect("CreateProcessW thread handle");
        // SAFETY: both handles are owned and live; the process is suspended.
        let tracked =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } != 0;
        // Even if assignment failed, install normally without automatic retry.
        // SAFETY: this is the primary thread of our suspended child.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            let error = io::Error::last_os_error();
            // Only this never-resumed child is stopped, not a running setup.
            // SAFETY: the process handle belongs to the newly created child.
            if unsafe { TerminateProcess(process.as_raw_handle(), 1) } == 0
                || unsafe { WaitForSingleObject(process.as_raw_handle(), 1000) } != WAIT_OBJECT_0
            {
                return Ok(InstallerExit::TimedOut);
            }
            return Err(error);
        }
        drop(thread);
        let millis = u32::try_from(timeouts.installer.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: process remains owned until return.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), millis) } != WAIT_OBJECT_0 {
            return Ok(InstallerExit::TimedOut);
        }
        let mut code = 0;
        // SAFETY: live process handle and writable exit-code storage.
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Ok(InstallerExit::TimedOut);
        }
        let code = i64::from(code);
        if matches!(code, 0 | 3010 | 1641) {
            // A successful install may have launched another process in the job.
            // Never wait for that process, or change successful-update timing.
            return Ok(InstallerExit::Code(code));
        }
        if !tracked {
            return Ok(InstallerExit::UntrackedCode(code));
        }
        let deadline = Instant::now() + timeouts.residual;
        loop {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: private owned job, writable accounting buffer of the prescribed size.
            if unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Ok(InstallerExit::TreeUnconfirmed(code));
            }
            if accounting.ActiveProcesses == 0 {
                return Ok(InstallerExit::Code(code));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(InstallerExit::TreeUnconfirmed(code));
            }
            std::thread::sleep(timeouts.poll.min(remaining));
        }
    }

    fn launch_app(&self, app_exe: &Path) -> io::Result<()> {
        let mut command = Command::new(app_exe);
        if let Some(dir) = app_exe.parent() {
            command.current_dir(dir);
        }
        // The app is a GUI program; the flag only keeps a console from appearing.
        command.creation_flags(CREATE_NO_WINDOW).spawn().map(drop)
    }

    fn notify(&self, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
        };
        let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
        let text = wide(text);
        let title = wide(crate::Identity::THIS_BUILD.product_name());
        // SAFETY: both UTF-16 strings are NUL-terminated and remain alive.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            )
        };
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}
