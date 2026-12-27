//! Event-driven OS low-memory pressure watchers (Linux PSI, Windows notification, macOS GCD).
use futures::channel::mpsc;

pub(super) struct Watcher {
    #[cfg(all(not(test), any(target_os = "linux", target_os = "macos", windows)))]
    _inner: platform::Inner,
    #[cfg(test)]
    _tx: mpsc::Sender<()>,
}

impl Watcher {
    pub(super) fn start(tx: mpsc::Sender<()>) -> Option<Self> {
        #[cfg(test)]
        return Some(Self { _tx: tx });
        #[cfg(all(not(test), any(target_os = "linux", target_os = "macos", windows)))]
        return platform::start(tx).map(|_inner| Self { _inner });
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
    use futures::channel::mpsc;
    use std::{io, os::fd::RawFd, thread::JoinHandle};

    const PSI_TRIGGER: &[u8] = b"some 150000 1000000\0";

    pub(super) struct Inner {
        stop_fd: RawFd,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            let one: u64 = 1;
            // SAFETY: `stop_fd` is a valid eventfd owned by `Inner`.
            unsafe { libc::write(self.stop_fd, (&raw const one).cast(), size_of::<u64>()) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe { libc::close(self.stop_fd) };
        }
    }

    pub(super) fn start(mut tx: mpsc::Sender<()>) -> Option<Inner> {
        // SAFETY: static NUL-terminated path and valid PSI trigger string.
        let psi = unsafe {
            libc::open(
                c"/proc/pressure/memory".as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
            )
        };
        if psi < 0 {
            return None;
        }
        let stop =
            if unsafe { libc::write(psi, PSI_TRIGGER.as_ptr().cast(), PSI_TRIGGER.len()) } >= 0 {
                unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) }
            } else {
                -1
            };
        if stop < 0 {
            unsafe { libc::close(psi) };
            return None;
        }
        let Ok(thread) = crate::worker::builder("evb-memory-pressure").spawn(move || {
            let mut fds = [
                libc::pollfd {
                    fd: psi,
                    events: libc::POLLPRI,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let err = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
            loop {
                (fds[0].revents, fds[1].revents) = (0, 0);
                // SAFETY: valid 2-element `pollfd` array.
                if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (fds[1].revents & (libc::POLLIN | err)) != 0
                    || (fds[0].revents & err) != 0
                    || ((fds[0].revents & libc::POLLPRI) != 0
                        && matches!(tx.try_send(()), Err(ref e) if e.is_disconnected()))
                {
                    break;
                }
            }
            unsafe { libc::close(psi) };
        }) else {
            unsafe {
                libc::close(psi);
                libc::close(stop);
            }
            return None;
        };
        Some(Inner {
            stop_fd: stop,
            thread: Some(thread),
        })
    }
}

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod platform {
    use futures::channel::mpsc;
    use std::{ptr::null, thread::JoinHandle};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
        },
    };

    const INITIAL_RECOVERY_WAIT_MS: u32 = 5_000;
    const MAX_RECOVERY_WAIT_MS: u32 = 120_000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMemoryResourceNotification(notification_type: u32) -> HANDLE;
        fn QueryMemoryResourceNotification(handle: HANDLE, state: *mut i32) -> i32;
    }

    pub(super) fn next_recovery_wait_ms(current_ms: u32) -> u32 {
        current_ms.saturating_mul(3).min(MAX_RECOVERY_WAIT_MS)
    }

    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);
    // SAFETY: Win32 event/notification handles may be waited on or closed from any thread.
    unsafe impl Send for SendHandle {}

    pub(super) struct Inner {
        stop_event: SendHandle,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            // SAFETY: valid manual-reset event owned by `Inner`.
            unsafe { SetEvent(self.stop_event.0) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe { CloseHandle(self.stop_event.0) };
        }
    }

    pub(super) fn start(mut tx: mpsc::Sender<()>) -> Option<Inner> {
        // SAFETY: `0` = LowMemoryResourceNotification; unnamed manual-reset event.
        let mem_h = unsafe { CreateMemoryResourceNotification(0) };
        if mem_h.is_null() || mem_h == INVALID_HANDLE_VALUE {
            return None;
        }
        let stop_h = unsafe { CreateEventW(null(), 1, 0, null()) };
        if stop_h.is_null() || stop_h == INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(mem_h) };
            return None;
        }
        let (mem, stop) = (SendHandle(mem_h), SendHandle(stop_h));
        let Ok(thread) = crate::worker::builder("evb-memory-pressure").spawn(move || {
            let (stop, mem) = (stop, mem);
            let handles = [stop.0, mem.0];
            'outer: loop {
                if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                    != WAIT_OBJECT_0 + 1
                    || matches!(tx.try_send(()), Err(ref e) if e.is_disconnected())
                {
                    break;
                }
                let mut wait_ms = INITIAL_RECOVERY_WAIT_MS;
                loop {
                    if unsafe { WaitForSingleObject(stop.0, wait_ms) } == WAIT_OBJECT_0 {
                        break 'outer;
                    }
                    let mut low: i32 = 0;
                    if unsafe { QueryMemoryResourceNotification(mem.0, &mut low) } == 0 || low == 0
                    {
                        break;
                    }
                    wait_ms = next_recovery_wait_ms(wait_ms);
                }
            }
            unsafe { CloseHandle(mem.0) };
        }) else {
            unsafe {
                CloseHandle(mem_h);
                CloseHandle(stop_h);
            }
            return None;
        };
        Some(Inner {
            stop_event: stop,
            thread: Some(thread),
        })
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
    use futures::channel::mpsc;
    use std::ffi::c_void;

    #[repr(C)]
    struct DispatchSourceType {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        static _dispatch_source_type_memorypressure: DispatchSourceType;
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(
            t: *const c_void,
            h: usize,
            m: usize,
            q: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(
            s: *mut c_void,
            h: unsafe extern "C" fn(*mut c_void),
        );
        fn dispatch_source_set_cancel_handler_f(
            s: *mut c_void,
            h: unsafe extern "C" fn(*mut c_void),
        );
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: *mut c_void);
        fn dispatch_release(object: *mut c_void);
    }

    unsafe extern "C" fn on_pressure(ctx: *mut c_void) {
        if !ctx.is_null() {
            // SAFETY: `ctx` is a live `Box<mpsc::Sender<()>>` until `on_cancel`.
            let _ = unsafe { (*ctx.cast::<mpsc::Sender<()>>()).clone() }.try_send(());
        }
    }

    unsafe extern "C" fn on_cancel(ctx: *mut c_void) {
        if !ctx.is_null() {
            // SAFETY: GCD invokes `on_cancel` once after all event callbacks finish.
            drop(unsafe { Box::from_raw(ctx.cast::<mpsc::Sender<()>>()) });
        }
    }

    pub(super) struct Inner(*mut c_void);

    impl Drop for Inner {
        fn drop(&mut self) {
            // SAFETY: cancels the source (`on_cancel` frees `ctx`) and releases our ref.
            unsafe {
                dispatch_source_cancel(self.0);
                dispatch_release(self.0);
            }
        }
    }

    pub(super) fn start(tx: mpsc::Sender<()>) -> Option<Inner> {
        // SAFETY: `0x2 | 0x4` = WARN | CRITICAL; `0x11` = QOS_CLASS_UTILITY.
        let source = unsafe {
            dispatch_source_create(
                (&raw const _dispatch_source_type_memorypressure).cast::<c_void>(),
                0,
                0x2 | 0x4,
                dispatch_get_global_queue(0x11, 0),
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
        Some(Inner(source))
    }
}
