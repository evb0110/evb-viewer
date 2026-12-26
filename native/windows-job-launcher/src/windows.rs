use std::ffi::{c_void, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER,
    ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_PATH_NOT_FOUND, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_OVERLAPPED};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PRIORITY_CLASS,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetExitCodeProcess, GetProcessId, GetProcessTimes, OpenProcess,
    QueryFullProcessImageNameW, ResumeThread, TerminateProcess, WaitForSingleObject,
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED, INFINITE,
    PROCESS_ACCESS_RIGHTS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOW,
};
use windows_sys::Win32::System::IO::{
    CreateIoCompletionPort, GetOverlappedResult, GetQueuedCompletionStatus,
    PostQueuedCompletionStatus, OVERLAPPED,
};

use crate::{
    format_filetime_iso8601, format_process_identity_json, parse_windows_command_line,
    quote_argument, ProcessIdentity, StartTimeResult,
};

// Standard Win32 job completion messages from <winnt.h>.
const JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO: u32 = 4;
const JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT: u32 = 9;
const JOB_OBJECT_MSG_JOB_MEMORY_LIMIT: u32 = 10;
const SHUTDOWN_COMPLETION_KEY: usize = 1;

// Native NT process info classes requiring only PROCESS_QUERY_LIMITED_INFORMATION.
const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;
const PROCESS_COMMAND_LINE_INFORMATION_CLASS: u32 = 60;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;

#[repr(C)]
struct NtProcessBasicInformation {
    exit_status: i32,
    peb_base_address: *mut c_void,
    affinity_mask: usize,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

#[repr(C)]
struct NtUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

fn handle(value: HANDLE) -> io::Result<OwnedHandle> {
    if value.is_null() || value == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // Every caller supplies a fresh, non-inheritable owning handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(value) })
    }
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn control_io(control: &File, bytes: &mut [u8], writing: bool) -> io::Result<()> {
    let event = handle(unsafe { CreateEventW(null(), 1, 0, null()) })?;
    let mut overlapped: OVERLAPPED = unsafe { zeroed() };
    overlapped.hEvent = event.as_raw_handle();
    let started = unsafe {
        if writing {
            WriteFile(
                control.as_raw_handle(),
                bytes.as_ptr(),
                bytes.len() as u32,
                null_mut(),
                &mut overlapped,
            )
        } else {
            ReadFile(
                control.as_raw_handle(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                null_mut(),
                &mut overlapped,
            )
        }
    };
    if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
        return Err(io::Error::last_os_error());
    }
    let mut transferred = 0;
    check(unsafe {
        GetOverlappedResult(control.as_raw_handle(), &overlapped, &mut transferred, 1)
    })?;
    if writing && transferred as usize != bytes.len() {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    Ok(())
}

fn query_active_processes(job: HANDLE) -> io::Result<u32> {
    let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
    check(unsafe {
        QueryInformationJobObject(
            job,
            JobObjectBasicAccountingInformation,
            (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            null_mut(),
        )
    })?;
    Ok(accounting.ActiveProcesses)
}

fn query_peak_memory_bytes(job: HANDLE) -> u64 {
    let mut extended: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    let ok = unsafe {
        QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&mut extended as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            null_mut(),
        )
    };
    if ok == 0 {
        return 0;
    }
    (extended
        .PeakJobMemoryUsed
        .max(extended.PeakProcessMemoryUsed)) as u64
}

fn launch_suspended(
    job: HANDLE,
    arguments: &[OsString],
    hide: bool,
    below_normal_priority: bool,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut command_line = Vec::new();
    for argument in arguments {
        if !command_line.is_empty() {
            command_line.push(b' ' as u16);
        }
        let wide: Vec<_> = argument.encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL in argument",
            ));
        }
        quote_argument(&wide, &mut command_line);
    }
    command_line.push(0);
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    startup.wShowWindow = if hide { 0 } else { 10 };
    // The launcher passes the target's pipes directly, including stdin
    // backpressure. Its separate control pipe and job handle are not inherited.
    startup.hStdInput = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    startup.hStdOutput = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    startup.hStdError = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    let creation_flags = CREATE_SUSPENDED
        | if hide { CREATE_NO_WINDOW } else { 0 }
        | if below_normal_priority {
            BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };
    check(unsafe {
        CreateProcessW(
            null(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            creation_flags,
            null(),
            null(),
            &startup,
            &mut process,
        )
    })?;
    let root = handle(process.hProcess)?;
    let thread = handle(process.hThread)?;
    if unsafe { AssignProcessToJobObject(job, root.as_raw_handle()) } == 0 {
        let error = io::Error::last_os_error();
        // Assignment failure must never run uncontained command code.
        check(unsafe { TerminateProcess(root.as_raw_handle(), 1) })?;
        if unsafe { WaitForSingleObject(root.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        return Err(error);
    }
    Ok((root, thread))
}

fn format_windows_spawn_error(error: &io::Error) -> String {
    let code = match error.raw_os_error().map(|v| v as u32) {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => "ENOENT",
        Some(ERROR_ACCESS_DENIED) => "EACCES",
        _ => "ESPAWN",
    };
    let detail = error.to_string().replace(['\r', '\n'], " ");
    format!("{code}: {detail}").chars().take(384).collect()
}

fn run_job(
    control: &mut File,
    arguments: &[OsString],
    hide: bool,
    memory_limit_bytes: Option<u64>,
    below_normal_priority: bool,
) -> io::Result<u32> {
    let job = Arc::new(handle(unsafe { CreateJobObjectW(null(), null()) })?);
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if below_normal_priority {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PRIORITY_CLASS;
        limits.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS;
    }
    if let Some(limit_bytes) = memory_limit_bytes {
        let limit = usize::try_from(limit_bytes).unwrap_or(usize::MAX);
        limits.BasicLimitInformation.LimitFlags |=
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.ProcessMemoryLimit = limit;
        limits.JobMemoryLimit = limit;
    }
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    })?;
    let completion = Arc::new(handle(unsafe {
        CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1)
    })?);
    let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
        CompletionKey: null_mut(),
        CompletionPort: completion.as_raw_handle(),
    };
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectAssociateCompletionPortInformation,
            (&association as *const JOBOBJECT_ASSOCIATE_COMPLETION_PORT).cast(),
            size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
        )
    })?;
    let (root, thread) =
        match launch_suspended(job.as_raw_handle(), arguments, hide, below_normal_priority) {
            Ok(handles) => handles,
            Err(error) => {
                let mut message = format!(
                    "spawn_error={}\nempty\n",
                    format_windows_spawn_error(&error)
                )
                .into_bytes();
                let _ = control_io(control, &mut message, true);
                return Ok(1);
            }
        };
    control_io(
        control,
        &mut format!("pid={}\n", unsafe { GetProcessId(root.as_raw_handle()) }).into_bytes(),
        true,
    )?;

    let memory_limit_exceeded = Arc::new(AtomicBool::new(false));
    let root_exited = Arc::new(AtomicBool::new(false));
    let iocp_job = Arc::clone(&job);
    let iocp_completion = Arc::clone(&completion);
    let iocp_memory_exceeded = Arc::clone(&memory_limit_exceeded);
    let iocp_root_exited = Arc::clone(&root_exited);
    let iocp_thread = std::thread::spawn(move || -> io::Result<()> {
        loop {
            let mut message = 0u32;
            let mut key = 0usize;
            let mut overlapped = null_mut();
            check(unsafe {
                GetQueuedCompletionStatus(
                    iocp_completion.as_raw_handle(),
                    &mut message,
                    &mut key,
                    &mut overlapped,
                    INFINITE,
                )
            })?;
            if key == 0
                && (message == JOB_OBJECT_MSG_PROCESS_MEMORY_LIMIT
                    || message == JOB_OBJECT_MSG_JOB_MEMORY_LIMIT)
            {
                iocp_memory_exceeded.store(true, Ordering::SeqCst);
                unsafe { TerminateJobObject(iocp_job.as_raw_handle(), 1) };
            }
            if iocp_root_exited.load(Ordering::SeqCst)
                && (key == SHUTDOWN_COMPLETION_KEY || message == JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO)
                && query_active_processes(iocp_job.as_raw_handle())? == 0
            {
                return Ok(());
            }
        }
    });

    let reader = control.try_clone()?;
    let control_job = Arc::clone(&job);
    std::thread::spawn(move || {
        let mut request = [0];
        // A termination byte, EOF, or a failed read all end ownership.
        // This also covers abrupt Electron death and worker termination.
        let _ = control_io(&reader, &mut request, false);
        unsafe { TerminateJobObject(control_job.as_raw_handle(), 1) };
    });
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    drop(thread);
    if unsafe { WaitForSingleObject(root.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut exit_code = 1;
    check(unsafe { GetExitCodeProcess(root.as_raw_handle(), &mut exit_code) })?;
    // No descendant may outlive its native invocation, including root crashes.
    check(unsafe { TerminateJobObject(job.as_raw_handle(), exit_code) })?;
    root_exited.store(true, Ordering::SeqCst);
    check(unsafe {
        PostQueuedCompletionStatus(
            completion.as_raw_handle(),
            0,
            SHUTDOWN_COMPLETION_KEY,
            null_mut(),
        )
    })?;
    iocp_thread
        .join()
        .map_err(|_| io::Error::other("Windows job completion watcher panicked"))??;

    if memory_limit_exceeded.load(Ordering::SeqCst) {
        let reported =
            query_peak_memory_bytes(job.as_raw_handle()).max(memory_limit_bytes.unwrap_or(0));
        let mut limit_message = format!("memory_limit={reported}\n").into_bytes();
        control_io(control, &mut limit_message, true)?;
    }

    // Only a fresh ActiveProcesses == 0 query permits the owner to reclaim
    // scratch and capacity. Root exit or closing a handle is not proof.
    let mut message = *b"empty\n";
    control_io(control, &mut message, true)?;
    Ok(exit_code)
}

pub fn run_job_mode(
    control_pipe: &OsStr,
    hide: bool,
    memory_limit_bytes: Option<u64>,
    below_normal_priority: bool,
    command_args: &[OsString],
) -> io::Result<u32> {
    let mut control = OpenOptions::new()
        // Overlapped I/O lets the lifetime read stay pending while an exit
        // proof is written. Synchronous duplicate handles serialize duplex I/O.
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .read(true)
        .write(true)
        .open(control_pipe)?;
    run_job(
        &mut control,
        command_args,
        hide,
        memory_limit_bytes,
        below_normal_priority,
    )
}

fn open_process_query(
    pid: u32,
    additional_access: PROCESS_ACCESS_RIGHTS,
) -> Result<OwnedHandle, StartTimeResult> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | additional_access,
            0,
            pid,
        )
    };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        let code = unsafe { GetLastError() };
        return Err(if code == ERROR_INVALID_PARAMETER {
            StartTimeResult::Gone
        } else {
            StartTimeResult::Denied
        });
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn read_handle_start_time(process: HANDLE) -> Option<String> {
    let mut creation: FILETIME = unsafe { zeroed() };
    let mut exit: FILETIME = unsafe { zeroed() };
    let mut kernel: FILETIME = unsafe { zeroed() };
    let mut user: FILETIME = unsafe { zeroed() };
    if unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    format_filetime_iso8601(ticks)
}

fn read_start_time(pid: u32, require_running: bool) -> StartTimeResult {
    if pid == 0 {
        return StartTimeResult::Gone;
    }
    let access = if require_running {
        PROCESS_SYNCHRONIZE
    } else {
        0
    };
    let process = match open_process_query(pid, access) {
        Ok(handle) => handle,
        Err(result) => return result,
    };
    // Windows retains an exited process object and its creation time as long
    // as another handle is open. The process object's signal proves exit.
    if require_running {
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => return StartTimeResult::Gone,
            WAIT_TIMEOUT => (),
            _ => return StartTimeResult::Denied,
        }
    }
    match read_handle_start_time(process.as_raw_handle()) {
        Some(start_time) => StartTimeResult::Found(start_time),
        None => StartTimeResult::Denied,
    }
}

fn read_executable_path(process: HANDLE) -> Option<String> {
    let mut capacity = 1024usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let mut len = buffer.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) };
        if ok != 0 {
            buffer.truncate(len as usize);
            return OsString::from_wide(&buffer).into_string().ok();
        }
        if unsafe { GetLastError() } == ERROR_INSUFFICIENT_BUFFER && capacity < 32_768 {
            capacity *= 2;
            continue;
        }
        return None;
    }
}

fn read_parent_pid(process: HANDLE) -> Option<u32> {
    let mut info: NtProcessBasicInformation = unsafe { zeroed() };
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_BASIC_INFORMATION_CLASS,
            (&mut info as *mut NtProcessBasicInformation).cast(),
            size_of::<NtProcessBasicInformation>() as u32,
            &mut returned,
        )
    };
    if status < 0 {
        return None;
    }
    u32::try_from(info.inherited_from_unique_process_id).ok()
}

fn read_command_line(process: HANDLE) -> Option<String> {
    let mut byte_len = 512u32;
    for _ in 0..4 {
        let word_count = (byte_len as usize).div_ceil(size_of::<usize>()).max(64);
        let mut backing = vec![0usize; word_count];
        let backing_bytes = backing.len() * size_of::<usize>();
        let mut required = 0u32;
        let status = unsafe {
            NtQueryInformationProcess(
                process,
                PROCESS_COMMAND_LINE_INFORMATION_CLASS,
                backing.as_mut_ptr().cast(),
                backing_bytes as u32,
                &mut required,
            )
        };
        if status >= 0 {
            let unicode = unsafe { &*(backing.as_ptr() as *const NtUnicodeString) };
            if unicode.length == 0 || unicode.buffer.is_null() {
                return Some(String::new());
            }
            let length_bytes = unicode.length as usize;
            if length_bytes % 2 != 0 {
                return None;
            }
            let base = backing.as_ptr() as usize;
            let end = base.checked_add(backing_bytes)?;
            let buf_addr = unicode.buffer as usize;
            let buf_end = buf_addr.checked_add(length_bytes)?;
            if buf_addr < base || buf_end > end || buf_addr % std::mem::align_of::<u16>() != 0 {
                return None;
            }
            let units = length_bytes / 2;
            let slice = unsafe { std::slice::from_raw_parts(unicode.buffer, units) };
            return Some(String::from_utf16_lossy(slice));
        }
        if (status == STATUS_INFO_LENGTH_MISMATCH
            || status == STATUS_BUFFER_TOO_SMALL
            || status == STATUS_BUFFER_OVERFLOW)
            && required > backing_bytes as u32
            && required <= 2 * 1024 * 1024
        {
            byte_len = required;
            continue;
        }
        return None;
    }
    None
}

pub fn read_process_identity(pid: u32) -> Option<ProcessIdentity> {
    if pid == 0 {
        return None;
    }
    let process = open_process_query(pid, 0).ok()?;
    let start_time = read_handle_start_time(process.as_raw_handle())?;
    let executable_path = read_executable_path(process.as_raw_handle())?;
    let parent_pid = read_parent_pid(process.as_raw_handle());
    let command_line = read_command_line(process.as_raw_handle()).unwrap_or_default();
    let arguments = parse_windows_command_line(&command_line);
    Some(ProcessIdentity {
        executable_path,
        arguments,
        start_time,
        parent_pid,
        environment: None,
    })
}

pub fn run_start_time_host() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if let Some(pid_text) = trimmed.strip_prefix("identity ") {
            if let Ok(pid) = pid_text.trim().parse::<u32>() {
                if pid > 0 {
                    if let Some(identity) = read_process_identity(pid) {
                        writeln!(out, "{}", format_process_identity_json(&identity))?;
                        out.flush()?;
                        continue;
                    }
                }
            }
            writeln!(out)?;
            out.flush()?;
            continue;
        }
        let running_pid = trimmed.strip_prefix("running ");
        if let Ok(pid) = running_pid.unwrap_or(trimmed).parse::<u32>() {
            if pid > 0 {
                match read_start_time(pid, running_pid.is_some()) {
                    StartTimeResult::Found(value) => writeln!(out, "{value}")?,
                    StartTimeResult::Gone if running_pid.is_some() => writeln!(out, "gone")?,
                    StartTimeResult::Gone => writeln!(out)?,
                    StartTimeResult::Denied => writeln!(out, "denied")?,
                }
            } else {
                writeln!(out)?;
            }
        } else {
            writeln!(out)?;
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        io::{BufReader, Read},
        process::{self, Child, Command, Stdio},
        sync::{atomic::AtomicU64, mpsc},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_LISTENING, ERROR_PIPE_NOT_CONNECTED,
        },
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::PIPE_ACCESS_DUPLEX,
    };

    const TIMEOUT: Duration = Duration::from_secs(4);
    const MEMORY_LIMIT: u64 = 24 * 1024 * 1024;
    static PIPE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    // The launcher opens a pipe client, so its windows-sys features omit Win32_System_Pipes.
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer_size: u32,
            in_buffer_size: u32,
            default_timeout: u32,
            attributes: *const SECURITY_ATTRIBUTES,
        ) -> HANDLE;
        fn ConnectNamedPipe(pipe: HANDLE, overlapped: *mut OVERLAPPED) -> i32;
    }

    fn poll_until<T>(
        deadline: Instant,
        description: &str,
        mut probe: impl FnMut() -> Option<T>,
    ) -> T {
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    // Isolate the launcher's blocking Win32 waits so a regression cannot hang libtest.
    struct Fixture(Child);

    impl Fixture {
        fn exit_code(&mut self, deadline: Instant) -> i32 {
            assert_eq!(
                unsafe { WaitForSingleObject(self.0.as_raw_handle(), remaining_ms(deadline)) },
                WAIT_OBJECT_0,
                "fixture did not exit"
            );
            self.0.try_wait().unwrap().unwrap().code().unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.try_wait().is_ok_and(|status| status.is_none()) {
                let _ = self.0.kill();
                unsafe { WaitForSingleObject(self.0.as_raw_handle(), 100) };
            }
        }
    }

    fn remaining_ms(deadline: Instant) -> u32 {
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32
    }

    fn fixture_arguments(name: &str) -> [OsString; 5] {
        [
            env::current_exe().unwrap().into_os_string(),
            "--ignored".into(),
            "--exact".into(),
            format!("windows::tests::{name}").into(),
            "--nocapture".into(),
        ]
    }

    fn fixture_command(name: &str) -> Command {
        let [exe, args @ ..] = fixture_arguments(name);
        let mut command = Command::new(exe);
        command.args(args);
        command
    }

    fn launch_job_fixture(target: &str) -> (Fixture, File, Instant) {
        // A message-mode server gets one complete launcher write per read. PIPE_NOWAIT
        // bounds server-side connect/read calls without affecting the overlapped client.
        const MESSAGE_MODE_NONBLOCKING: u32 = 0x4 | 0x2 | 0x1;
        let sequence = PIPE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let pipe_path = format!(r"\\.\pipe\evb-launcher-test-{}-{sequence}", process::id());
        let name: Vec<_> = OsStr::new(&pipe_path).encode_wide().chain([0]).collect();
        let server = handle(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                MESSAGE_MODE_NONBLOCKING,
                1,
                2048,
                2048,
                0,
                null(),
            )
        })
        .unwrap();
        if unsafe { ConnectNamedPipe(server.as_raw_handle(), null_mut()) } == 0 {
            assert_eq!(unsafe { GetLastError() }, ERROR_PIPE_LISTENING);
        }
        let deadline = Instant::now() + TIMEOUT;
        let fixture = Fixture(
            fixture_command("job_supervisor_fixture")
                .env("EVB_LAUNCHER_TEST_PIPE", pipe_path)
                .env("EVB_LAUNCHER_TEST_TARGET", target)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );

        (fixture, File::from(server), deadline)
    }

    fn control_message(pipe: &mut File, deadline: Instant) -> String {
        let mut bytes = [0u8; 2048];
        poll_until(deadline, "control pipe message", || {
            let mut count = 0u32;
            let ok = unsafe {
                ReadFile(
                    pipe.as_raw_handle(),
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    &mut count,
                    null_mut(),
                )
            };
            if ok != 0 {
                if count == 0 {
                    panic!("control pipe closed before the next message");
                }
                return Some(String::from_utf8(bytes[..count as usize].to_vec()).unwrap());
            }
            match unsafe { GetLastError() } {
                ERROR_NO_DATA | ERROR_PIPE_LISTENING => None,
                ERROR_BROKEN_PIPE => panic!("control pipe closed before the next message"),
                code => panic!(
                    "control pipe read: {}",
                    io::Error::from_raw_os_error(code as i32)
                ),
            }
        })
    }

    fn message_value<'a>(message: &'a str, prefix: &str) -> &'a str {
        message
            .strip_prefix(prefix)
            .and_then(|value| value.strip_suffix('\n'))
            .unwrap_or_else(|| {
                panic!("expected {prefix} message, received {message:?}");
            })
    }

    fn control_pid(pipe: &mut File, deadline: Instant) -> u32 {
        let pid = message_value(&control_message(pipe, deadline), "pid=")
            .parse()
            .unwrap();
        assert_ne!(pid, 0);
        pid
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_supervisor_fixture() {
        let pipe = env::var_os("EVB_LAUNCHER_TEST_PIPE").unwrap();
        let target = env::var("EVB_LAUNCHER_TEST_TARGET").unwrap();
        let (arguments, limit, below_normal) = match target.as_str() {
            "0" | "42" => (fixture_arguments("job_exit_fixture").to_vec(), None, false),
            "tree" | "eof" => (fixture_arguments("job_tree_fixture").to_vec(), None, false),
            "priority-tree" => (
                fixture_arguments("job_priority_tree_fixture").to_vec(),
                None,
                true,
            ),
            "normal-tree" => (
                fixture_arguments("job_priority_tree_fixture").to_vec(),
                None,
                false,
            ),
            "memory" => (
                fixture_arguments("job_memory_fixture").to_vec(),
                Some(MEMORY_LIMIT),
                false,
            ),
            "memory-tree" => (
                fixture_arguments("job_memory_tree_fixture").to_vec(),
                Some(MEMORY_LIMIT),
                false,
            ),
            _ => panic!("unknown fixture target: {target}"),
        };
        let result = run_job_mode(&pipe, true, limit, below_normal, &arguments);
        if target == "eof" {
            let error = result.unwrap_err();
            assert!(
                matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
                ),
                "expected the final control write to fail after EOF: {error}"
            );
            process::exit(0);
        }
        process::exit(result.unwrap() as i32);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_exit_fixture() {
        let code: i32 = env::var("EVB_LAUNCHER_TEST_TARGET")
            .unwrap()
            .parse()
            .unwrap();
        process::exit(code);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_tree_fixture() {
        let mut descendant = Fixture(
            fixture_command("job_leaf_fixture")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        // The terminating test acquires both process handles before closing the pipe.
        writeln!(io::stdout().lock(), "descendant={}", descendant.0.id()).unwrap();
        descendant.exit_code(Instant::now() + TIMEOUT);
        process::exit(77);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_leaf_fixture() {
        thread::sleep(TIMEOUT);
        process::exit(77);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_priority_tree_fixture() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS;

        // Explicitly request NORMAL_PRIORITY_CLASS when spawning the grandchild
        // to prove the Win32 Job Object's JOB_OBJECT_LIMIT_PRIORITY_CLASS clamps
        // descendants even if a child tries to raise their priority.
        let mut descendant = Fixture(
            fixture_command("job_leaf_fixture")
                .creation_flags(NORMAL_PRIORITY_CLASS)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        writeln!(io::stdout().lock(), "descendant={}", descendant.0.id()).unwrap();
        descendant.exit_code(Instant::now() + TIMEOUT);
        process::exit(77);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_memory_tree_fixture() {
        let mut descendant = Fixture(
            fixture_command("job_memory_fixture")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        descendant.exit_code(Instant::now() + TIMEOUT);
        process::exit(77);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn job_memory_fixture() {
        let mut buffer = Vec::<u8>::new();
        if buffer
            .try_reserve_exact(MEMORY_LIMIT as usize + 1024 * 1024)
            .is_ok()
        {
            buffer.resize(MEMORY_LIMIT as usize + 1024 * 1024, 1);
        }
        // Keep the process and any successful allocation alive for the job notification.
        thread::sleep(TIMEOUT);
        std::hint::black_box(buffer);
        process::exit(77);
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn start_time_host_fixture() {
        writeln!(io::stdout().lock(), "protocol-ready").unwrap();
        run_start_time_host().unwrap();
        process::exit(0);
    }

    #[test]
    fn spawn_errors_preserve_protocol_codes_and_stay_on_one_bounded_line() {
        for (os_code, protocol_code) in
            [(2, "ENOENT"), (3, "ENOENT"), (5, "EACCES"), (193, "ESPAWN")]
        {
            let error = io::Error::from_raw_os_error(os_code);
            assert_eq!(
                format_windows_spawn_error(&error),
                format!(
                    "{protocol_code}: {}",
                    error.to_string().replace(['\r', '\n'], " ")
                )
            );
        }
        let error = io::Error::other(format!("first\r\n{}", "x".repeat(400)));
        let formatted = format_windows_spawn_error(&error);
        assert!(formatted.starts_with("ESPAWN: first  xxx"));
        assert_eq!(formatted.chars().count(), 384);
    }

    #[test]
    fn job_preserves_zero_and_nonzero_root_exit_codes_and_reports_empty() {
        for code in [0, 42] {
            let (mut supervisor, mut pipe, deadline) = launch_job_fixture(&code.to_string());
            control_pid(&mut pipe, deadline);
            assert_eq!(control_message(&mut pipe, deadline), "empty\n");
            // Keep the server open while the client exits with the root's status.
            assert_eq!(supervisor.exit_code(deadline), code);
        }
    }

    fn assert_control_ends_job_tree(target: &str) {
        let (mut supervisor, mut pipe, deadline) = launch_job_fixture(target);
        let pid = control_pid(&mut pipe, deadline);
        let root = open_process_query(pid, PROCESS_SYNCHRONIZE).unwrap();
        let stdout = supervisor.0.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        let reader = thread::spawn(move || {
            let pid = BufReader::new(stdout).lines().find_map(|line| {
                line.unwrap()
                    .split_once("descendant=")
                    .map(|(_, pid)| pid.parse::<u32>().unwrap())
            });
            let _ = send.send(pid);
        });
        let descendant_pid = receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .unwrap();
        reader.join().unwrap();
        let descendant = open_process_query(descendant_pid, PROCESS_SYNCHRONIZE).unwrap();
        let identity = read_process_identity(descendant_pid).unwrap();
        assert_eq!(identity.parent_pid, Some(pid));
        assert_eq!(
            identity.arguments,
            fixture_arguments("job_leaf_fixture").map(|arg| arg.into_string().unwrap())
        );
        for process in [&root, &descendant] {
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
        }

        if target == "eof" {
            drop(pipe);
        } else {
            pipe.write_all(b"q").unwrap();
            assert_eq!(control_message(&mut pipe, deadline), "empty\n");
            for process in [&root, &descendant] {
                assert_eq!(
                    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                    WAIT_OBJECT_0
                );
            }
        }
        assert_eq!(supervisor.exit_code(deadline), i32::from(target != "eof"));
        for process in [&root, &descendant] {
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                WAIT_OBJECT_0
            );
            let mut exit_code = 0;
            check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut exit_code) }).unwrap();
            assert_eq!(exit_code, 1, "fixture must be terminated by the job");
        }
    }

    #[test]
    fn control_byte_terminates_root_and_descendant_before_empty() {
        assert_control_ends_job_tree("tree");
    }

    #[test]
    fn control_eof_terminates_root_and_descendant() {
        assert_control_ends_job_tree("eof");
    }

    #[test]
    fn job_memory_limit_reports_bytes_before_empty_and_terminates_root() {
        let (mut supervisor, mut pipe, deadline) = launch_job_fixture("memory");
        control_pid(&mut pipe, deadline);
        let message = control_message(&mut pipe, deadline);
        let reported: u64 = message_value(&message, "memory_limit=").parse().unwrap();
        assert!(reported >= MEMORY_LIMIT, "reported peak: {reported}");
        assert_eq!(control_message(&mut pipe, deadline), "empty\n");
        assert_eq!(supervisor.exit_code(deadline), 1);
    }

    #[test]
    fn assignment_failure_refuses_execution_and_reaps_the_suspended_process() {
        let executable = std::env::current_exe().unwrap().into_os_string();
        let error =
            super::launch_suspended(std::ptr::null_mut(), &[executable], true, false).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(6));
    }

    #[test]
    fn reads_current_process_start_time_and_identity() {
        let pid = process::id();
        let identity = read_process_identity(pid).expect("current process identity");
        assert!(!identity.executable_path.is_empty());
        assert_eq!(
            std::fs::canonicalize(&identity.executable_path).unwrap(),
            std::fs::canonicalize(env::current_exe().unwrap()).unwrap()
        );
        assert!(identity
            .parent_pid
            .is_some_and(|parent| parent != 0 && parent != pid));
        assert_eq!(identity.arguments, env::args().collect::<Vec<_>>());
        assert!(!identity.start_time.is_empty());
        let start = StartTimeResult::Found(identity.start_time);
        assert_eq!(read_start_time(pid, false), start);
        assert_eq!(read_start_time(pid, true), start);
    }

    #[test]
    fn reports_nonexistent_processes() {
        for pid in [0, u32::MAX] {
            assert_eq!(read_start_time(pid, false), StartTimeResult::Gone);
            assert_eq!(read_start_time(pid, true), StartTimeResult::Gone);
            assert!(read_process_identity(pid).is_none());
        }
    }

    #[test]
    fn start_time_host_answers_identity_running_missing_and_invalid_requests() {
        let deadline = Instant::now() + TIMEOUT;
        let mut host = Fixture(
            fixture_command("start_time_host_fixture")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let pid = process::id();
        let identity = read_process_identity(pid).unwrap();
        let mut input = host.0.stdin.take().unwrap();
        writeln!(input, "{pid}\nrunning {pid}\nidentity {pid}\n4294967295\nrunning 4294967295\nidentity 4294967295\ninvalid").unwrap();
        drop(input);
        let mut stdout = host.0.stdout.take().unwrap();
        let reader = thread::spawn(move || {
            let mut output = String::new();
            stdout.read_to_string(&mut output).unwrap();
            output
        });
        assert_eq!(host.exit_code(deadline), 0);
        let output = reader.join().unwrap();
        let mut lines = output
            .lines()
            .skip_while(|line| !line.ends_with("protocol-ready"));
        assert!(
            lines.next().is_some(),
            "fixture did not start the protocol: {output:?}"
        );
        assert_eq!(
            lines.collect::<Vec<_>>(),
            [
                identity.start_time.clone(),
                identity.start_time.clone(),
                format_process_identity_json(&identity),
                String::new(),
                "gone".into(),
                String::new(),
                String::new(),
            ]
        );
    }

    #[test]
    fn reports_exit_while_a_process_handle_is_still_open() {
        let job = handle(unsafe { CreateJobObjectW(null(), null()) }).unwrap();
        let executable = std::env::current_exe().unwrap().into_os_string();
        let (process, _thread) =
            launch_suspended(job.as_raw_handle(), &[executable], true, false).unwrap();
        let process_handle = process.as_raw_handle();
        let pid = unsafe { GetProcessId(process_handle) };
        assert_eq!(query_active_processes(job.as_raw_handle()).unwrap(), 1);
        let live = read_start_time(pid, true);
        // 259 is STILL_ACTIVE when queried as an exit code, but also a valid exit code.
        let deadline = Instant::now() + TIMEOUT;
        check(unsafe { TerminateProcess(process_handle, 259) }).unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(process_handle, remaining_ms(deadline)) },
            WAIT_OBJECT_0
        );

        let StartTimeResult::Found(creation_time) = live else {
            panic!("suspended process must be live");
        };
        assert_eq!(
            read_start_time(pid, false),
            StartTimeResult::Found(creation_time)
        );
        assert_eq!(read_start_time(pid, true), StartTimeResult::Gone);
        poll_until(deadline, "empty job", || {
            (query_active_processes(job.as_raw_handle()).unwrap() == 0).then_some(())
        });
    }

    #[test]
    fn below_normal_priority_applies_priority_class_to_suspended_child() {
        use windows_sys::Win32::System::Threading::GetPriorityClass;

        let job = handle(unsafe { CreateJobObjectW(null(), null()) }).unwrap();
        let executable = std::env::current_exe().unwrap().into_os_string();
        let (process, _thread) =
            launch_suspended(job.as_raw_handle(), &[executable], true, true).unwrap();
        let process_handle = process.as_raw_handle();
        let priority = unsafe { GetPriorityClass(process_handle) };
        assert_eq!(priority, BELOW_NORMAL_PRIORITY_CLASS);
        let deadline = Instant::now() + TIMEOUT;
        check(unsafe { TerminateProcess(process_handle, 0) }).unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(process_handle, remaining_ms(deadline)) },
            WAIT_OBJECT_0
        );
    }

    #[test]
    fn below_normal_priority_enforces_priority_class_on_root_and_grandchild() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, NORMAL_PRIORITY_CLASS,
        };

        let inherited_priority = unsafe { GetPriorityClass(GetCurrentProcess()) };
        assert_ne!(inherited_priority, 0);

        let (mut supervisor, mut pipe, deadline) = launch_job_fixture("priority-tree");
        let root_pid = control_pid(&mut pipe, deadline);
        let stdout = supervisor.0.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        let reader = thread::spawn(move || {
            let pid = BufReader::new(stdout).lines().find_map(|line| {
                line.unwrap()
                    .split_once("descendant=")
                    .map(|(_, pid)| pid.parse::<u32>().unwrap())
            });
            let _ = send.send(pid);
        });
        let grandchild_pid = receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .unwrap();
        reader.join().unwrap();

        let root = open_process_query(root_pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        let grandchild =
            open_process_query(grandchild_pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert_eq!(
            unsafe { GetPriorityClass(root.as_raw_handle()) },
            BELOW_NORMAL_PRIORITY_CLASS,
            "root child must run at BELOW_NORMAL_PRIORITY_CLASS"
        );
        assert_eq!(
            unsafe { GetPriorityClass(grandchild.as_raw_handle()) },
            BELOW_NORMAL_PRIORITY_CLASS,
            "grandchild must be clamped to BELOW_NORMAL_PRIORITY_CLASS by the job object even when spawned with NORMAL_PRIORITY_CLASS"
        );
        pipe.write_all(b"q").unwrap();
        assert_eq!(control_message(&mut pipe, deadline), "empty\n");
        assert_eq!(supervisor.exit_code(deadline), 1);

        // Verify the default launcher contract (without --below-normal-priority)
        // preserves the caller's priority class on root and does not clamp the
        // grandchild's explicit NORMAL_PRIORITY_CLASS.
        let (mut supervisor, mut pipe, deadline) = launch_job_fixture("normal-tree");
        let root_pid = control_pid(&mut pipe, deadline);
        let stdout = supervisor.0.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        let reader = thread::spawn(move || {
            let pid = BufReader::new(stdout).lines().find_map(|line| {
                line.unwrap()
                    .split_once("descendant=")
                    .map(|(_, pid)| pid.parse::<u32>().unwrap())
            });
            let _ = send.send(pid);
        });
        let grandchild_pid = receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .unwrap();
        reader.join().unwrap();

        let root = open_process_query(root_pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        let grandchild =
            open_process_query(grandchild_pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert_eq!(
            unsafe { GetPriorityClass(root.as_raw_handle()) },
            inherited_priority,
            "default contract must preserve caller priority class on root"
        );
        assert_eq!(
            unsafe { GetPriorityClass(grandchild.as_raw_handle()) },
            NORMAL_PRIORITY_CLASS,
            "default contract must not install JOB_OBJECT_LIMIT_PRIORITY_CLASS clamp"
        );
        pipe.write_all(b"q").unwrap();
        assert_eq!(control_message(&mut pipe, deadline), "empty\n");
        assert_eq!(supervisor.exit_code(deadline), 1);
    }

    #[test]
    fn job_memory_limit_enforces_limit_on_grandchild_and_terminates_tree() {
        let (mut supervisor, mut pipe, deadline) = launch_job_fixture("memory-tree");
        control_pid(&mut pipe, deadline);
        let message = control_message(&mut pipe, deadline);
        let reported: u64 = message_value(&message, "memory_limit=").parse().unwrap();
        assert!(reported >= MEMORY_LIMIT, "reported peak: {reported}");
        assert_eq!(control_message(&mut pipe, deadline), "empty\n");
        assert_eq!(supervisor.exit_code(deadline), 1);
    }
}
