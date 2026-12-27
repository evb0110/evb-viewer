//! Event-driven OS low-memory pressure watchers with zero idle-waking timers.
//!
//! - Windows: `CreateMemoryResourceNotification(LowMemoryResourceNotification)`
//!   waited alongside a stop event on one blocked thread.
//! - macOS: GCD `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` on a global utility queue.
//! - Linux: `/proc/pressure/memory` (PSI) trigger waited via `poll(POLLPRI)`
//!   alongside an `eventfd` stop handle. If PSI is unavailable, returns `None`
//!   without starting any polling loop.
use futures::channel::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signal {
    LowMemory,
    #[cfg_attr(not(windows), allow(dead_code))]
    Recovered,
}

pub(super) struct Watcher {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "macos", windows)))]
    _inner: platform::Inner,
    #[cfg(test)]
    _tx: mpsc::Sender<Signal>,
}

impl Watcher {
    pub(super) fn start(tx: mpsc::Sender<Signal>) -> Option<Self> {
        #[cfg(test)]
        {
            // Keep `TestAppContext` deterministic: never spawn real OS watcher
            // threads whose teardown would wake GPUI's single-threaded TestScheduler.
            Some(Self { _tx: tx })
        }
        #[cfg(all(not(test), any(target_os = "linux", target_os = "macos", windows)))]
        {
            platform::start(tx).map(|_inner| Self { _inner })
        }
        #[cfg(all(not(test), not(any(target_os = "linux", target_os = "macos", windows))))]
        {
            let _ = tx;
            None
        }
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
mod platform {
    use super::Signal;
    use futures::channel::mpsc;
    use std::{io, os::fd::RawFd, thread::JoinHandle};

    /// Trigger when memory stall reaches >= 150 ms in a 1 s window.
    const PSI_TRIGGER: &[u8] = b"some 150000 1000000\0";

    pub(super) struct Inner {
        stop_fd: RawFd,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            let one: u64 = 1;
            // SAFETY: `stop_fd` is a valid eventfd owned by `Inner`.
            unsafe {
                libc::write(
                    self.stop_fd,
                    (&raw const one).cast(),
                    std::mem::size_of::<u64>(),
                );
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            // SAFETY: thread has joined, so `stop_fd` has no remaining users.
            unsafe {
                libc::close(self.stop_fd);
            }
        }
    }

    pub(super) fn start(mut tx: mpsc::Sender<Signal>) -> Option<Inner> {
        // SAFETY: NUL-terminated static path; `O_CLOEXEC` prevents leaking into children.
        let psi_fd = unsafe {
            libc::open(
                c"/proc/pressure/memory".as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
            )
        };
        if psi_fd < 0 {
            return None;
        }
        // SAFETY: `psi_fd` is an open PSI trigger fd and `PSI_TRIGGER` is NUL-terminated.
        let written =
            unsafe { libc::write(psi_fd, PSI_TRIGGER.as_ptr().cast(), PSI_TRIGGER.len()) };
        if written < 0 {
            // SAFETY: closing failed fd.
            unsafe { libc::close(psi_fd) };
            return None;
        }
        // SAFETY: standard Linux eventfd creation.
        let stop_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if stop_fd < 0 {
            // SAFETY: closing `psi_fd` on error path.
            unsafe { libc::close(psi_fd) };
            return None;
        }

        let spawned = crate::worker::builder("evb-memory-pressure").spawn(move || {
            let mut fds = [
                libc::pollfd {
                    fd: psi_fd,
                    events: libc::POLLPRI,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            loop {
                fds[0].revents = 0;
                fds[1].revents = 0;
                // SAFETY: valid two-element `pollfd` array; blocks with zero CPU until event or stop.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (fds[1].revents
                    & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL))
                    != 0
                {
                    break;
                }
                if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    break;
                }
                if (fds[0].revents & libc::POLLPRI) != 0
                    && matches!(tx.try_send(Signal::LowMemory), Err(ref err) if err.is_disconnected())
                {
                    break;
                }
            }
            // SAFETY: `psi_fd` is owned solely by this thread.
            unsafe { libc::close(psi_fd) };
        });

        match spawned {
            Ok(thread) => Some(Inner {
                stop_fd,
                thread: Some(thread),
            }),
            Err(_) => {
                // SAFETY: thread never started, so close both fds now.
                unsafe {
                    libc::close(psi_fd);
                    libc::close(stop_fd);
                }
                None
            }
        }
    }
}

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod platform {
    use super::Signal;
    use futures::channel::mpsc;
    use std::{ptr::null, thread::JoinHandle};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
        },
    };

    const LOW_MEMORY_RESOURCE_NOTIFICATION: u32 = 0;
    const INITIAL_RECOVERY_WAIT_MS: u32 = 5_000;
    const MAX_RECOVERY_WAIT_MS: u32 = 120_000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMemoryResourceNotification(notification_type: u32) -> HANDLE;
        fn QueryMemoryResourceNotification(
            resource_notification_handle: HANDLE,
            resource_state: *mut i32,
        ) -> i32;
    }

    pub(super) fn next_recovery_wait_ms(current_ms: u32) -> u32 {
        current_ms.saturating_mul(3).min(MAX_RECOVERY_WAIT_MS)
    }

    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);
    // SAFETY: Win32 kernel event/notification handles may be waited on or closed from any thread.
    unsafe impl Send for SendHandle {}

    pub(super) struct Inner {
        stop_event: SendHandle,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            // SAFETY: `stop_event` is a valid manual-reset event handle owned by `Inner`.
            unsafe {
                SetEvent(self.stop_event.0);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            // SAFETY: worker thread has exited.
            unsafe {
                CloseHandle(self.stop_event.0);
            }
        }
    }

    pub(super) fn start(mut tx: mpsc::Sender<Signal>) -> Option<Inner> {
        // SAFETY: `LOW_MEMORY_RESOURCE_NOTIFICATION` (0) is a documented enum value.
        let mem_handle =
            unsafe { CreateMemoryResourceNotification(LOW_MEMORY_RESOURCE_NOTIFICATION) };
        if mem_handle.is_null() || mem_handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: unnamed manual-reset initially nonsignaled event.
        let stop_event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if stop_event.is_null() || stop_event == INVALID_HANDLE_VALUE {
            // SAFETY: closing `mem_handle` on error path.
            unsafe { CloseHandle(mem_handle) };
            return None;
        }

        let mem = SendHandle(mem_handle);
        let stop = SendHandle(stop_event);
        let spawned = crate::worker::builder("evb-memory-pressure").spawn(move || {
            let stop = stop;
            let mem = mem;
            let handles = [stop.0, mem.0];
            'outer: loop {
                // SAFETY: both handles stay valid until after this thread joins.
                let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if result == WAIT_OBJECT_0 {
                    break;
                }
                if result == WAIT_OBJECT_0 + 1 {
                    if matches!(tx.try_send(Signal::LowMemory), Err(ref err) if err.is_disconnected())
                    {
                        break;
                    }
                    // Windows `LowMemoryResourceNotification` is level-triggered:
                    // it stays signaled for the entire duration of low memory.
                    // Wait for memory to leave the low state before re-arming so
                    // lasting pressure never causes a 5-second release/reload loop.
                    let mut wait_ms = INITIAL_RECOVERY_WAIT_MS;
                    loop {
                        // SAFETY: `stop` stays valid until this thread exits.
                        if unsafe { WaitForSingleObject(stop.0, wait_ms) } == WAIT_OBJECT_0 {
                            break 'outer;
                        }
                        let mut low: i32 = 0;
                        // SAFETY: `mem.0` is a valid memory resource notification handle.
                        let ok = unsafe { QueryMemoryResourceNotification(mem.0, &mut low) };
                        if ok == 0 || low == 0 {
                            if ok != 0
                                && low == 0
                                && matches!(tx.try_send(Signal::Recovered), Err(ref err) if err.is_disconnected())
                            {
                                break 'outer;
                            }
                            break;
                        }
                        wait_ms = next_recovery_wait_ms(wait_ms);
                    }
                    continue;
                }
                break;
            }
            // SAFETY: `mem` is owned solely by this thread.
            unsafe { CloseHandle(mem.0) };
        });

        match spawned {
            Ok(thread) => Some(Inner {
                stop_event: stop,
                thread: Some(thread),
            }),
            Err(_) => {
                // SAFETY: thread never started, so close both handles now.
                unsafe {
                    CloseHandle(mem_handle);
                    CloseHandle(stop_event);
                }
                None
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn windows_recovery_wait_backs_off_to_cap() {
            assert_eq!(next_recovery_wait_ms(INITIAL_RECOVERY_WAIT_MS), 15_000);
            assert_eq!(next_recovery_wait_ms(15_000), 45_000);
            assert_eq!(next_recovery_wait_ms(45_000), MAX_RECOVERY_WAIT_MS);
            assert_eq!(
                next_recovery_wait_ms(MAX_RECOVERY_WAIT_MS),
                MAX_RECOVERY_WAIT_MS
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
mod platform {
    use super::Signal;
    use futures::channel::mpsc;
    use std::ffi::c_void;

    const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x2;
    const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x4;
    const QOS_CLASS_UTILITY: isize = 0x11;

    #[repr(C)]
    struct DispatchSourceType {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        static _dispatch_source_type_memorypressure: DispatchSourceType;
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(
            source_type: *const c_void,
            handle: usize,
            mask: usize,
            queue: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(
            source: *mut c_void,
            handler: unsafe extern "C" fn(*mut c_void),
        );
        fn dispatch_source_set_cancel_handler_f(
            source: *mut c_void,
            handler: unsafe extern "C" fn(*mut c_void),
        );
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: *mut c_void);
        fn dispatch_release(object: *mut c_void);
    }

    unsafe extern "C" fn on_pressure(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` is a live `Box<mpsc::Sender<Signal>>` owned by the dispatch source until cancel.
        let mut tx = unsafe { (*ctx.cast::<mpsc::Sender<Signal>>()).clone() };
        let _ = tx.try_send(Signal::LowMemory);
    }

    unsafe extern "C" fn on_cancel(ctx: *mut c_void) {
        if !ctx.is_null() {
            // SAFETY: GCD invokes the cancel handler once after all event callbacks finish.
            let _ = unsafe { Box::from_raw(ctx.cast::<mpsc::Sender<Signal>>()) };
        }
    }

    pub(super) struct Inner {
        source: *mut c_void,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            if !self.source.is_null() {
                // SAFETY: cancels the source (triggering `on_cancel` to free context) and releases our ref.
                unsafe {
                    dispatch_source_cancel(self.source);
                    dispatch_release(self.source);
                }
            }
        }
    }

    pub(super) fn start(tx: mpsc::Sender<Signal>) -> Option<Inner> {
        // SAFETY: standard libdispatch global utility queue and memory-pressure source creation.
        let queue = unsafe { dispatch_get_global_queue(QOS_CLASS_UTILITY, 0) };
        let source = unsafe {
            dispatch_source_create(
                (&raw const _dispatch_source_type_memorypressure).cast::<c_void>(),
                0,
                DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL,
                queue,
            )
        };
        if source.is_null() {
            return None;
        }
        let ctx = Box::into_raw(Box::new(tx)).cast::<c_void>();
        // SAFETY: `source` owns `ctx` until `on_cancel` drops it.
        unsafe {
            dispatch_set_context(source, ctx);
            dispatch_source_set_event_handler_f(source, on_pressure);
            dispatch_source_set_cancel_handler_f(source, on_cancel);
            dispatch_resume(source);
        }
        Some(Inner { source })
    }
}
