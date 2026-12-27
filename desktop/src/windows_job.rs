//! Shared control-pipe setup for the engine and assistant Windows job launcher.
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::FromRawHandle, process::CommandExt},
    path::Path,
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
    System::{
        Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
        Threading::CREATE_NO_WINDOW,
    },
};

/// The server end of the launcher's control pipe. It is not inheritable.
pub type Control = File;

/// Prevents a console subsystem child from flashing a console window.
pub fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub fn command(
    launcher: &Path,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    suffix: &str,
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
    command
        .arg(&name)
        .arg("1")
        .arg("--")
        .arg(program)
        .args(args);
    hide_console(&mut command);
    Ok((command, control))
}
