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
    let description = strings.text("errors.runtime.startupDescription");
    stderr_line!("{title}. {description}");
    if let Some(log) = log {
        log.record(serde_json::json!({
            "event": "startup-failed", "title": title, "description": description,
        }));
    }
    dialog(title, description);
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

#[cfg(windows)]
fn dialog(title: &str, description: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let (title, description) = (wide(title), wide(description));
    // SAFETY: both buffers are NUL terminated and live through the modal call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            description.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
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
