//! Shared control-pipe setup and option formatting for the engine and assistant
//! Windows job launcher.
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};
#[cfg(windows)]
use std::{
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::FromRawHandle, process::CommandExt},
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
    System::{
        Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
        Threading::CREATE_NO_WINDOW,
    },
};

/// Resource constraints applied when spawning a helper process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub memory_limit_bytes: Option<u64>,
    pub below_normal_priority: bool,
}

/// Formats the launcher argument list for `evb-windows-job-launcher.exe`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn format_args(
    pipe_name: &str,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    options: LaunchOptions,
) -> Vec<OsString> {
    let mut out = Vec::new();
    out.push(OsString::from(pipe_name));
    out.push(OsString::from("1"));
    if let Some(limit) = options.memory_limit_bytes.filter(|&bytes| bytes > 0) {
        out.push(OsString::from("--memory-limit-bytes"));
        out.push(OsString::from(limit.to_string()));
    }
    if options.below_normal_priority {
        out.push(OsString::from("--below-normal-priority"));
    }
    out.push(OsString::from("--"));
    out.push(program.as_os_str().to_os_string());
    out.extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
    out
}

/// The server end of the launcher's control pipe. It is not inheritable.
#[cfg(windows)]
pub type Control = File;

/// Prevents a console subsystem child from flashing a console window.
#[cfg(windows)]
pub fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn command(
    launcher: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    suffix: &str,
) -> io::Result<(Command, Control)> {
    command_with_options(launcher, program, args, suffix, LaunchOptions::default())
}

#[cfg(windows)]
pub fn command_with_options(
    launcher: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    suffix: &str,
    options: LaunchOptions,
) -> io::Result<(Command, Control)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        r"\\.\pipe\evb-viewer-next{suffix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
    let pipe = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle that nothing else owns.
    let control = unsafe { File::from_raw_handle(pipe) };
    let mut command = Command::new(launcher);
    command.args(format_args(&name, program, args, options));
    hide_console(&mut command);
    Ok((command, control))
}
