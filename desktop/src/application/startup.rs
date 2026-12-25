//! A startup error can precede GPUI or leave it without a window to prompt in.
use crate::{
    shell::catalog::{Strings, language},
    store::fsio,
    workspace::session::Trace,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Seek as _, SeekFrom, Write as _},
    path::Path,
    thread,
    time::Duration,
};

pub(crate) struct Failure(pub(super) io::Error, pub(super) Strings);

impl From<io::Error> for Failure {
    // A profile or instance claim can fail before the settings are loaded.
    fn from(error: io::Error) -> Self {
        Self(error, saved_language())
    }
}

fn saved_language() -> Strings {
    super::profile_root()
        .map(|profile| language_of(&profile))
        .unwrap_or_default()
}

/// Only reads. A settings file that another process owns must stay as it is.
fn language_of(profile: &Path) -> Strings {
    fs::read(profile.join("settings.json"))
        .ok()
        .and_then(|bytes| language_in(&bytes))
        .map_or_else(Strings::default, Strings::new)
}

fn language_in(settings: &[u8]) -> Option<usize> {
    let settings: serde_json::Value = crate::bounded_json::from_slice(settings).ok()?;
    Some(language(settings["locale"].as_str()?))
}

/// What the user can do about `error`, and the system's own words for support.
fn describe(strings: &Strings, error: &io::Error) -> String {
    use io::ErrorKind::*;
    let key = match error.kind() {
        WouldBlock => return strings.text("errors.runtime.startupInUse").to_owned(),
        StorageFull | QuotaExceeded => "errors.runtime.startupDiskFull",
        PermissionDenied | ReadOnlyFilesystem => "errors.runtime.startupNoAccess",
        _ => "errors.runtime.startupFailed",
    };
    let folder = fsio::folder_of(error)
        .map(Path::to_owned)
        .or_else(|| super::profile_root().ok())
        // The folder a link leads to can be the one that refuses.
        .or_else(|| super::profile_spelling().ok())
        .map(|folder| present(&folder).display().to_string())
        .unwrap_or_default();
    format!(
        "{}\n\n{error}",
        strings.text(key).replace("{path}", &folder)
    )
}

/// The user cannot change a folder that is not there, only the one that refuses it.
fn present(folder: &Path) -> &Path {
    folder
        .ancestors()
        .find(|path| path.symlink_metadata().is_ok())
        .unwrap_or(folder)
}

impl Failure {
    pub(crate) fn report(self, log: Option<&Path>) {
        let Self(error, strings) = self;
        stderr_line!("evb-viewer-next: {error}");
        show(&strings, &error, log.and_then(Trace::open).as_deref());
    }
}

pub(crate) fn show(strings: &Strings, error: &io::Error, log: Option<&Trace>) {
    let title = strings.text("errors.runtime.startupTitle");
    let description = describe(strings, error);
    #[cfg(windows)]
    let description = if super::graphics::software_failed() {
        strings.text(super::graphics::CANNOT_DRAW_KEY).to_owned()
    } else {
        description
    };
    stderr_line!("{title}. {description}");
    if let Some(log) = log {
        log.record(serde_json::json!({
            "event": "startup-failed", "title": title, "description": description,
        }));
    }
    dialog(title, &description);
}

/// Says once how many files did not reach the Combine list. Explorer starts one process for each.
pub(super) fn not_added(profile: &Path, files: usize) -> io::Result<()> {
    count_missed(profile, files, Duration::from_secs(3), |files| {
        let strings = language_of(profile);
        dialog(
            strings.text("combinePdf.title"),
            &strings.count("combinePdf.notAdded", files),
        );
    })
}

/// Adds `files` to the count that all these processes share. The one that gets the lock waits until
/// the count rests for `quiet` and tells it; the others end.
fn count_missed(
    profile: &Path,
    files: usize,
    quiet: Duration,
    mut tell: impl FnMut(usize),
) -> io::Result<()> {
    let count = profile.join("native-combine-missed");
    let lock = profile.join("native-combine-missed.lock");
    fsio::assert_no_symlink(&count)?;
    fsio::assert_no_symlink(&lock)?;
    let open = |path: &Path| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    };
    let missed = || fs::metadata(&count).map_or(0, |file| file.len() as usize);
    // The count has a lock of its own, so that nothing is added between reading and emptying it.
    // It is never deleted: a process could still add to a deleted file.
    let mut dots = open(&count)?;
    dots.lock()?;
    dots.seek(SeekFrom::End(0))?;
    dots.write_all(&vec![b'.'; files])?;
    drop(dots);
    let take = || -> io::Result<usize> {
        let dots = open(&count)?;
        dots.lock()?;
        let files = dots.metadata()?.len() as usize;
        dots.set_len(0)?;
        Ok(files)
    };
    // Looks again after unlocking: a process that came while the lock was held has ended.
    while missed() > 0 {
        let lock = open(&lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(()),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        let mut seen = 0;
        while seen != missed() {
            seen = missed();
            thread::sleep(quiet);
        }
        let files = take()?;
        if files > 0 {
            tell(files);
        }
        lock.unlock()?;
    }
    Ok(())
}

/// Asks whether to open a profile that another computer may still use. None
/// stands for one with the name of this computer.
#[cfg(unix)]
pub(super) fn open_anyway(computer: Option<&str>) -> bool {
    let strings = saved_language();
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

/// Not a dialog, which would keep this process and the profile.
#[cfg(target_os = "linux")]
pub(super) fn still_installing(strings: &Strings) {
    let text = strings.text("updates.stillInstalling");
    stderr_line!("{text}");
    evb_updater::linux::tell(text);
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
    fn every_language_says_what_to_do_about_each_cause() {
        for (code, _) in crate::shell::catalog::LANGUAGES {
            let settings = format!(r#"{{"version":1,"locale":"{code}"}}"#);
            let strings = Strings::new(language_in(settings.as_bytes()).unwrap());
            let mut texts = std::collections::BTreeSet::new();
            for kind in [
                io::ErrorKind::WouldBlock,
                io::ErrorKind::StorageFull,
                io::ErrorKind::PermissionDenied,
                io::ErrorKind::Other,
            ] {
                let text = describe(&strings, &io::Error::new(kind, "system words"));
                assert!(!text.contains("errors.") && !text.contains('{'), "{text}");
                texts.insert(text);
            }
            assert_eq!(texts.len(), 4, "{code}");
        }
        // The folder that refused is named, or the one that does not let it be made.
        let base = crate::store::testing::scratch("refused");
        for folder in [base.clone(), base.join("missing").join("store")] {
            let error = fsio::at(&folder, io::ErrorKind::PermissionDenied.into());
            let error = fsio::at(Path::new("/later"), error);
            let text = describe(&Strings::default(), &error);
            let named = text.lines().next().unwrap();
            assert!(named.ends_with(&*base.to_string_lossy()), "{text}");
        }
        std::fs::remove_dir_all(base).unwrap();
        assert_eq!(language_in(b"\0\0"), None);
        let half = br#"{"authorName":"half \ud83d","locale":"de"}"#;
        assert_eq!(language_in(half), language_in(br#"{"locale":"de"}"#));
        let german = Strings::new(language_in(br#"{"locale":"de"}"#).unwrap());
        assert!(describe(&german, &io::ErrorKind::Other.into()).starts_with("Die App"));
    }

    #[test]
    fn processes_that_reach_no_app_share_one_message() {
        let profile = tempfile::tempdir().unwrap();
        let told = std::sync::Mutex::new(Vec::new());
        thread::scope(|scope| {
            for _ in 0..40 {
                scope.spawn(|| {
                    count_missed(profile.path(), 2, Duration::from_secs(1), |files| {
                        told.lock().unwrap().push(files);
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(told.into_inner().unwrap(), [80]);
    }

    #[test]
    fn a_file_missed_while_others_are_told_is_never_lost() {
        let profile = tempfile::tempdir().unwrap();
        let told = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        // No pause: every count is read while others add to it.
                        count_missed(profile.path(), 1, Duration::ZERO, |files| {
                            told.fetch_add(files, std::sync::atomic::Ordering::Relaxed);
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(told.into_inner(), 16 * 50);
    }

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
