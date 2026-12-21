//! SIGTERM and SIGHUP end the session as a system shutdown (BASE
//! `mainProcess.ts` on Linux and macOS). The handler only writes a byte to a
//! pipe; a thread of its own reads it and asks the coordinator, so the 4.5 s
//! system clock runs even when the GPUI thread does not answer. Child
//! processes get the default dispositions back when they exec.
use std::{
    io,
    sync::atomic::{AtomicI32, Ordering},
    thread,
};

static WAKE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    let fd = WAKE.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write(2) is async-signal-safe, and the pipe is never closed.
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn install() -> io::Result<()> {
    let mut fds = [0; 2];
    // SAFETY: plain descriptor calls on descriptors this function owns.
    unsafe {
        check(libc::pipe(fds.as_mut_ptr()))?;
        for fd in fds {
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        }
        // A full pipe already holds a wake: the handler must never block.
        check(libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK))?;
    }
    let read = fds[0];
    thread::Builder::new()
        .name("evb-signals".into())
        .spawn(move || {
            let mut byte = 0u8;
            loop {
                // SAFETY: reads one byte into a local buffer.
                let count = unsafe { libc::read(read, (&raw mut byte).cast(), 1) };
                match count {
                    1 => super::system_shutdown(),
                    -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                    _ => return,
                }
            }
        })?;
    WAKE.store(fds[1], Ordering::Relaxed);
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installs a handler that only calls write(2).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            check(libc::sigemptyset(&mut action.sa_mask))?;
            check(libc::sigaction(signal, &action, std::ptr::null_mut()))?;
        }
    }
    Ok(())
}
