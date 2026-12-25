//! A startup error can precede GPUI or leave it without a window to prompt in.
use crate::{shell::catalog::Strings, workspace::session::Trace};
use std::{io, path::Path};

pub(crate) struct Failure(pub(super) io::Error, pub(super) Strings);

impl From<io::Error> for Failure {
    // A profile or instance claim can fail before we know the user's language.
    fn from(error: io::Error) -> Self {
        Self(error, Strings::default())
    }
}

impl Failure {
    pub(crate) fn report(self, log: Option<&Path>) {
        let Self(error, strings) = self;
        stderr_line!("evb-viewer-next: {error}");
        show(&strings, log.and_then(Trace::open).as_deref());
    }
}

pub(crate) fn show(strings: &Strings, log: Option<&Trace>) {
    let title = strings.text("errors.runtime.startupTitle");
    #[cfg(windows)]
    let description = if super::graphics::software_failed() {
        super::graphics::CANNOT_DRAW_KEY
    } else {
        "errors.runtime.startupDescription"
    };
    #[cfg(not(windows))]
    let description = "errors.runtime.startupDescription";
    let description = strings.text(description);
    stderr_line!("{title}. {description}");
    if let Some(log) = log {
        log.record(serde_json::json!({
            "event": "startup-failed", "title": title, "description": description,
        }));
    }
    dialog(title, description);
}

/// Asks whether to open a profile that another computer may still use. None
/// stands for one with the name of this computer.
#[cfg(unix)]
pub(super) fn open_anyway(computer: Option<&str>) -> bool {
    let strings = Strings::default();
    let question = match computer {
        Some(name) => strings
            .text("errors.runtime.startupOtherComputer")
            .replace("{name}", name),
        None => strings
            .text("errors.runtime.startupSameNameComputer")
            .to_owned(),
    };
    stderr_line!("{question}");
    confirm(
        crate::version::product_name(),
        &question,
        strings.text("errors.runtime.startupOpenAnyway"),
        strings.text("menu.quit"),
    )
}

/// The lock on Windows is an open file handle, so it never outlives its owner.
#[cfg(windows)]
pub(super) fn open_anyway(_: Option<&str>) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn confirm(title: &str, question: &str, open: &str, quit: &str) -> bool {
    use std::process::{Command, Stdio};
    // None if the helper is missing or crashed, so the user saw no question.
    let ask = |program: &str, args: &[&str]| Command::new(program).args(args).status().ok()?.code();
    // Return presses kdialog's "yes" button, so that one has to be Quit.
    let answer = ask(
        "kdialog",
        &[
            "--title",
            title,
            "--yes-label",
            quit,
            "--no-label",
            open,
            "--warningyesno",
            question,
        ],
    );
    if let Some(code) = answer {
        // kdialog also ends with 1 when it loses the display, at a logout for
        // example. Without a display it cannot even tell its version.
        return code == 1
            && Command::new("kdialog")
                .arg("--version")
                .stdout(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
    }
    ask(
        "zenity",
        &[
            "--question",
            "--no-markup",
            "--default-cancel",
            "--title",
            title,
            "--ok-label",
            open,
            "--cancel-label",
            quit,
            "--text",
            question,
        ],
    ) == Some(0)
}

#[cfg(target_os = "macos")]
fn confirm(title: &str, question: &str, open: &str, quit: &str) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;
    let Some(main) = MainThreadMarker::new() else {
        return false;
    };
    objc2::rc::autoreleasepool(|_| {
        // The application singleton does not yet exist this early.
        let _app = NSApplication::sharedApplication(main);
        let alert = NSAlert::new(main);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(question));
        // Return presses the first button.
        alert.addButtonWithTitle(&NSString::from_str(quit));
        alert.addButtonWithTitle(&NSString::from_str(open));
        alert.runModal() == NSAlertSecondButtonReturn
    })
}

#[cfg(target_os = "linux")]
fn dialog(title: &str, description: &str) {
    use std::process::Command;
    // Both desktop helpers are optional. Do not show a second dialog if
    // the user closed the first one with Escape (a non-zero exit status).
    if std::env::var_os("PATH").is_some()
        && Command::new("kdialog")
            .args(["--title", title, "--error", description])
            .status()
            .is_err()
    {
        let _ = Command::new("zenity")
            .args([
                "--error",
                "--no-markup",
                "--title",
                title,
                "--text",
                description,
            ])
            .status();
    }
}

/// On a thread of its own, as the modal call would otherwise run the messages of
/// a window that failed half way.
#[cfg(windows)]
pub(super) fn dialog(title: &str, description: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let (title, description) = (wide(title), wide(description));
    let shown = std::thread::spawn(move || {
        // SAFETY: both buffers are NUL terminated and live through the modal call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                description.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            )
        };
    });
    let _ = shown.join();
}

#[cfg(target_os = "macos")]
fn dialog(title: &str, description: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    objc2::rc::autoreleasepool(|_| {
        // The application singleton may not yet exist on a pre-GPUI failure.
        let _app = NSApplication::sharedApplication(main);
        let alert = NSAlert::new(main);
        alert.setAlertStyle(NSAlertStyle::Critical);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(description));
        alert.runModal();
    });
}

#[cfg(any(windows, test))]
fn installing_notice_with<T>(
    ownership: T,
    strings: &Strings,
    send: impl FnOnce(&str, &str, u32, bool),
) {
    drop(ownership);
    send(
        crate::version::product_name(),
        strings.text("updates.systemInstalling"),
        15,
        false,
    );
}

/// Use a session-owned notice. A modal reader process would keep the old
/// image alive and could prevent the installer from replacing it.
#[cfg(windows)]
pub(super) fn installing_notice(store: Option<crate::store::Store>, strings: &Strings) {
    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSSendMessageW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK};
    installing_notice_with(store, strings, |title, message, timeout, wait| {
        stderr_line!("{message}");
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
        let (title, message) = (wide(title), wide(message));
        let mut response = 0;
        // SAFETY: Both UTF-16 buffers are NUL terminated and live through the
        // call; lengths are text bytes excluding NUL. Only the current local
        // session is addressed, and the OS owns the notice after it returns.
        let ok = unsafe {
            WTSSendMessageW(
                WTS_CURRENT_SERVER_HANDLE,
                WTS_CURRENT_SESSION,
                title.as_ptr(),
                ((title.len() - 1) * 2) as u32,
                message.as_ptr(),
                ((message.len() - 1) * 2) as u32,
                MB_OK | MB_ICONINFORMATION,
                timeout,
                &mut response,
                i32::from(wait),
            )
        };
        if ok == 0 {
            stderr_line!(
                "Could not show update notice: {}",
                io::Error::last_os_error()
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_notice_releases_profile_and_sends_without_waiting() {
        use std::cell::Cell;
        struct Owned<'a>(&'a Cell<bool>);
        impl Drop for Owned<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let dropped = Cell::new(false);
        let sent = Cell::new(false);
        let strings = Strings::new(crate::shell::catalog::language("en"));
        installing_notice_with(
            Owned(&dropped),
            &strings,
            |title, message, timeout, wait| {
                assert!(dropped.get());
                assert_eq!(title, crate::version::product_name());
                assert_eq!(message, "Installing update…");
                assert_eq!(timeout, 15);
                assert!(!wait);
                sent.set(true);
            },
        );
        assert!(
            sent.get(),
            "a launch that yields to the installer must notify"
        );
    }
}
