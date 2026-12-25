//! Windows ends the session (log off, restart, shutdown, or the Restart
//! Manager closing the app) with `WM_QUERYENDSESSION` and `WM_ENDSESSION`
//! to every top-level window. BASE prevents the end, runs its system
//! shutdown and exits within 4.5 s (`query-session-end`, `mainProcess.ts`).
//!
//! A hidden top-level window on a thread of its own answers here, so the
//! GPUI thread stays free to write the drafts and checkpoints. Once created, it
//! calls `gpui_platform_windows::defer_end_session()` so GPUI's own helper
//! window does not exit the process on `WM_ENDSESSION` before preservation
//! finishes. While unsaved work exists, the window names a block reason
//! (`ShutdownBlockReasonCreate`), and it refuses the query if preservation has
//! failed or not settled within Windows' answer time; the process then exits
//! on the system clock and the end continues. Once the session does end, the
//! answer waits for the process to exit, within the system clock.
use std::{cell::RefCell, sync::mpsc, thread, time::Duration};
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

thread_local! {
    static STATE: RefCell<super::EndSession> = RefCell::new(super::EndSession::default());
}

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
    let critical = lparam as u32 & ENDSESSION_CRITICAL != 0;
    let allow = STATE.with(|state| {
        state.borrow_mut().query(
            critical,
            unsaved_reason,
            |reason| {
                let wide_reason = wide(reason);
                // SAFETY: `window` belongs to this thread, and `wide_reason` outlives the call.
                unsafe { ShutdownBlockReasonCreate(window, wide_reason.as_ptr()) };
            },
            || {
                // SAFETY: `window` belongs to this thread.
                unsafe { ShutdownBlockReasonDestroy(window) };
            },
            || super::preserve_for_query(QUERY),
            || {
                super::system_shutdown();
                super::wait_preservation_settled(QUERY)
            },
        )
    });
    if !allow {
        super::send(super::Request::EndCalledOff);
    }
    LRESULT::from(allow)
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
            if wparam == 0 {
                super::send(super::Request::EndCalledOff);
            }
            STATE.with(|state| {
                state.borrow_mut().end(
                    wparam != 0,
                    || {
                        // SAFETY: `window` belongs to this thread.
                        unsafe { ShutdownBlockReasonDestroy(window) };
                    },
                    || {
                        super::system_shutdown();
                        // The session ends once this returns.
                        super::hold_until_exit(
                            super::Clocks::BASE.system,
                            |bound| {
                                let _ = super::wait_preservation_settled(bound);
                            },
                            thread::sleep,
                        );
                    },
                );
            });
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
                gpui_platform_windows::defer_end_session();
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
