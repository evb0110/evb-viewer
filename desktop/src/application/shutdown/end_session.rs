//! Windows ends the session (log off, restart, shutdown, or the Restart
//! Manager closing the app) with `WM_QUERYENDSESSION` and `WM_ENDSESSION`
//! to every top-level window. BASE prevents the end, runs its system
//! shutdown and exits within 4.5 s (`query-session-end`, `mainProcess.ts`).
//!
//! A hidden top-level window on a thread of its own answers here, so the
//! GPUI thread stays free to write the drafts and checkpoints. The query
//! starts the system shutdown and is answered once preservation settles,
//! because GPUI's own window exits the process on the `WM_ENDSESSION` that
//! follows. While unsaved work exists, the window names a block reason
//! (`ShutdownBlockReasonCreate`), and it refuses the query if preservation has
//! not settled within Windows' answer time; the process then exits on the
//! system clock and the end continues.
use std::{sync::mpsc, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy},
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, ENDSESSION_CRITICAL, GetMessageW, MSG,
        RegisterClassW, TranslateMessage, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
        WS_EX_TOOLWINDOW,
    },
};

/// The GPUI thread answers whether unsaved work exists well within this.
const ASK: Duration = Duration::from_millis(500);
/// Within Windows' five seconds for an answer to the query.
const QUERY: Duration = Duration::from_millis(3_500);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The reason to show when unsaved work exists. A GPUI thread that does not answer may hold some.
fn unsaved_reason() -> Option<String> {
    let (done, answer) = mpsc::channel();
    if !super::send(super::Request::Unsaved(done)) {
        return None;
    }
    match answer.recv_timeout(ASK) {
        Ok(reason) => reason,
        Err(mpsc::RecvTimeoutError::Timeout) => Some(crate::version::product_name().to_owned()),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
    }
}

fn query(window: HWND, lparam: LPARAM) -> LRESULT {
    let reason = unsaved_reason().map(|reason| wide(&reason));
    super::system_shutdown();
    if let Some(reason) = &reason {
        // SAFETY: `window` belongs to this thread, and `reason` outlives the call.
        unsafe { ShutdownBlockReasonCreate(window, reason.as_ptr()) };
    }
    // GPUI's own window exits the process on WM_ENDSESSION, which follows this answer.
    let preserved = super::wait_preserved(QUERY);
    if preserved && reason.is_some() {
        // SAFETY: as above.
        unsafe { ShutdownBlockReasonDestroy(window) };
    }
    // Only unsaved work refuses, and a critical end cannot be refused.
    LRESULT::from(preserved || reason.is_none() || lparam as u32 & ENDSESSION_CRITICAL != 0)
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => query(window, lparam),
        WM_ENDSESSION => {
            if wparam != 0 {
                // The session ends once this returns: hold it until the work is durable.
                super::system_shutdown();
                super::wait_preserved(super::Clocks::BASE.system);
            }
            0
        }
        // SAFETY: the default procedure for this window's other messages.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

pub(super) fn install() {
    let spawned = thread::Builder::new()
        .name("evb-end-session".into())
        .spawn(|| {
            let class = wide("EvbViewerNextEndSession");
            // SAFETY: registers and creates a hidden window owned by this thread, then pumps its
            // messages until the process ends.
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let mut description: WNDCLASSW = std::mem::zeroed();
                description.lpfnWndProc = Some(procedure);
                description.hInstance = instance;
                description.lpszClassName = class.as_ptr();
                if RegisterClassW(&description) == 0 {
                    stderr_line!(
                        "evb-viewer-next: cannot handle session end: {}",
                        std::io::Error::last_os_error()
                    );
                    return;
                }
                // Top-level, never shown: only top-level windows receive the session messages.
                let window = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    class.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if window.is_null() {
                    stderr_line!(
                        "evb-viewer-next: cannot handle session end: {}",
                        std::io::Error::last_os_error()
                    );
                    return;
                }
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        });
    if let Err(error) = spawned {
        stderr_line!("evb-viewer-next: cannot handle session end: {error}");
    }
}
