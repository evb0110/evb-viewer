//! A startup error can precede GPUI or leave it without a window to prompt in.
use crate::{
    shell::catalog::{Strings, language},
    store::{fsio, installed::left_out},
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
pub(super) fn describe(strings: &Strings, error: &io::Error) -> String {
    let (error, exposed) = left_out::exposed_by(error);
    let mut text = describe_cause(strings, error);
    for folder in exposed {
        text += "\n\n";
        text += &left_out::notice(strings, "errors.workspace.documentExposed", folder);
    }
    text
}

fn describe_cause(strings: &Strings, error: &io::Error) -> String {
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
    // The message can wait for the user, or never come.
    crate::app_log::flush();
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

/// The longest wait for a helper or service that has shown the user nothing yet.
#[cfg(target_os = "linux")]
const UNSEEN: Duration = Duration::from_secs(3);

/// Asks with a desktop helper. None if the user saw nothing, as the helper is
/// missing, hangs, crashed or has no display: then it cannot even tell its version.
/// Escape also ends with an error, but is an answer.
/// Without a `bus` that answers it is told of none: it would wait for it before its window.
#[cfg(target_os = "linux")]
fn helper(program: impl AsRef<std::ffi::OsStr>, args: &[&str], bus: bool) -> Option<i32> {
    use std::{
        process::{Command, Stdio},
        time::Instant,
    };
    let command = || {
        let mut command = Command::new(program.as_ref());
        if !bus {
            command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null");
        }
        command
    };
    let mut version = command()
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let end = Instant::now() + UNSEEN;
    let works = loop {
        match version.try_wait().ok()? {
            Some(status) => break status.success(),
            None if Instant::now() >= end => {
                let _ = version.kill();
                let _ = version.wait();
                break false;
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    works.then(|| command().args(args).status().ok()?.code())?
}

#[cfg(target_os = "linux")]
fn confirm(title: &str, question: &str, open: &str, quit: &str) -> bool {
    let bus = session_bus(zbus::connection::Builder::session()).is_ok();
    // Return presses kdialog's "yes" button, so that one has to be Quit.
    let answer = helper(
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
        bus,
    );
    if let Some(code) = answer {
        return code == 1;
    }
    helper(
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
        bus,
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
    let zenity = [
        "--error",
        "--no-markup",
        "--title",
        title,
        "--text",
        description,
    ];
    let bus = session_bus(zbus::connection::Builder::session());
    let answers = bus.is_ok();
    // All helpers are optional. The first one that the user saw is the last.
    if helper(
        "kdialog",
        &["--title", title, "--error", description],
        answers,
    )
    .is_none()
        && helper("zenity", &zenity, answers).is_none()
        && let Err(error) = bus.and_then(|bus| notify(bus, title, description))
    {
        stderr_line!("Could not show the message: {error}");
        crate::app_log::flush();
        let text = format!("{title}\n\n{description}");
        let _ = std::process::Command::new("xmessage")
            .args(["-center", &text])
            .status();
    }
}

/// A bus or service that does not answer is left behind on its thread.
#[cfg(target_os = "linux")]
fn answer<T: Send + 'static>(
    call: impl Future<Output = zbus::Result<T>> + Send + 'static,
) -> zbus::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || tx.send(futures_lite::future::block_on(call)));
    rx.recv_timeout(UNSEEN)
        .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into()))
}

#[cfg(target_os = "linux")]
fn session_bus(address: zbus::connection::Builder<'static>) -> zbus::Result<zbus::Connection> {
    answer(async { address.build().await })
}

/// A desktop notification that stays until the user closes it.
#[cfg(target_os = "linux")]
fn notify(bus: zbus::Connection, title: &str, description: &str) -> zbus::Result<()> {
    use std::collections::HashMap;
    use zbus::Variant;
    let title = title.to_owned();
    // The text may hold markup.
    let text = description.replace('&', "&amp;").replace('<', "&lt;");
    answer(async move {
        let critical = HashMap::from([("urgency", Variant::from(2_u8))]);
        let name = "org.freedesktop.Notifications";
        bus.call_method(
            Some(name),
            "/org/freedesktop/Notifications",
            Some(name),
            "Notify",
            &(
                crate::version::product_name(),
                0_u32,
                "evb-viewer",
                title.as_str(),
                text.as_str(),
                [""; 0].as_slice(),
                critical,
                0_i32,
            ),
        )
        .await?;
        Ok(())
    })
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

/// Inert window shown while startup checks the document store.
pub(super) struct StartupShell(gpui::FocusHandle);

impl gpui::Focusable for StartupShell {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.0.clone()
    }
}

pub(super) fn open_shell(
    cx: &mut gpui::App,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<StartupShell>>> {
    use gpui::*;
    let bounds = WindowBounds::Windowed(Bounds::centered(None, size(px(520.0), px(280.0)), cx));
    let titlebar = TitlebarOptions {
        title: Some(crate::version::product_name().into()),
        ..Default::default()
    };
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(400.0), px(220.0))),
        titlebar: Some(titlebar),
        ..Default::default()
    };
    cx.open_window(opts, |window, cx| {
        window.on_window_should_close(cx, |_, cx| super::startup_shell_should_close(cx));
        cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            StartupShell(focus)
        })
    })
}

impl gpui::Render for StartupShell {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use super::StartupPhase as Phase;
        use crate::shell::status::{Message as _, Voice};
        use crate::ui::{Dialog, DialogButton as Btn, ProgressBar};
        use gpui::{div, prelude::*};
        let active = &cx.global::<crate::shell::settings::Settings>().active;
        let (s, startup) = (&active.strings, &cx.global::<super::Workspace>().startup);
        let waiting = startup.waiting_files();
        let quit = s.text("menu.quit");
        let checking = s.text("errors.runtime.checkingSavedWork");
        let on_quit = |_: &mut gpui::Window, cx: &mut gpui::App| super::quit_action(cx);
        let on_cancel = |_: &mut gpui::Window, cx: &mut gpui::App| {
            if let Phase::Checking(c) = &mut cx.global_mut::<super::Workspace>().startup.phase {
                *c = false;
                cx.refresh_windows();
            }
        };
        let product = crate::version::product_name();
        let dialog = match &startup.phase {
            Phase::Checking(true) => {
                let cancel = s.text("common.cancel");
                Dialog::new(&self.0, product)
                    .fullscreen(true)
                    .description(s.count("errors.runtime.quitWaitingDescription", waiting))
                    .on_dismiss(cancel, on_cancel)
                    .child(ProgressBar::new("startup-progress", checking))
                    .button(Btn::secondary(cancel, on_cancel))
                    .button(Btn::danger(quit, on_quit))
            }
            Phase::Failed(msg) => Dialog::new(&self.0, s.text("errors.runtime.startupTitle"))
                .fullscreen(true)
                .body_description(msg.clone())
                .button(Btn::primary(s.text("common.close"), on_quit)),
            phase => {
                let stop = !matches!(phase, Phase::Checking(_) | Phase::SessionInstalled);
                let msg = if stop {
                    s.text("errors.runtime.stoppingStartup")
                } else {
                    checking
                };
                let muted = crate::shell::theme::Theme::new(active.dark).muted;
                Dialog::new(&self.0, product)
                    .fullscreen(true)
                    .description(msg)
                    .child(ProgressBar::new("startup-progress", msg))
                    .button(Btn::secondary(quit, on_quit).disabled(stop))
                    .when(!stop && waiting > 0, |d| {
                        let w = s.count("errors.runtime.waitingFiles", waiting);
                        d.child(
                            div()
                                .id("startup-waiting")
                                .message(Voice::Status, w.clone())
                                .text_color(muted)
                                .child(w),
                        )
                    })
            }
        };
        div().size_full().relative().child(dialog)
    }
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
        // Work that an older version would delete is named too, and the cause stays the first.
        let work = Path::new("/store/documents/work");
        let full = || io::Error::new(io::ErrorKind::StorageFull, "system words");
        let text = describe(
            &Strings::default(),
            &left_out::with_exposed(full(), vec![work.to_owned()]),
        );
        let warning = left_out::notice(
            &Strings::default(),
            "errors.workspace.documentExposed",
            work,
        );
        let cause = describe(&Strings::default(), &full());
        assert_eq!(text, format!("{cause}\n\n{warning}"));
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

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_helper_that_showed_its_window_has_an_answer() {
        let folder = tempfile::tempdir().unwrap();
        let version = |code| format!("[ \"$1\" = --version ] && exit {code}\n");
        for (name, script, answer) in [
            ("return", version(0) + "exit 0", Some(0)),
            ("escape", version(0) + "exit 2", Some(2)),
            ("no-display", version(1) + "exit 1", None),
            ("no-library", "exit 127".to_owned(), None),
            ("crash", "kill -ABRT $$".to_owned(), None),
            ("hangs", "exec sleep 60".to_owned(), None),
        ] {
            let program = folder.path().join(name);
            crate::test_exec::write_script(&program, &format!("#!/bin/sh\n{script}\n"));
            assert_eq!(helper(&program, &["--error"], true), answer, "{name}");
        }
        assert_eq!(helper(folder.path().join("missing"), &[], true), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_session_bus_that_never_answers_does_not_hold_the_message() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("bus");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        thread::spawn(move || listener.incoming().collect::<Vec<_>>());
        let address = format!("unix:path={}", socket.display());
        let bus = zbus::connection::Builder::address(address.as_str());
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || tx.send(session_bus(bus).is_err()));
        assert_eq!(rx.recv_timeout(UNSEEN * 3), Ok(true));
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

    #[gpui::test]
    fn startup_shell_renders_all_states_with_accessible_controls(cx: &mut gpui::TestAppContext) {
        use super::super::{Activation, StartupPhase, Workspace, install_test_workspace};
        use crate::shell::settings::Settings;
        use std::path::PathBuf;

        cx.update(|cx| {
            crate::field::install(cx);
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            install_test_workspace(cx);
            cx.global_mut::<Workspace>().startup.phase = StartupPhase::Checking(false);
        });
        let open = cx.update(open_shell);
        cx.run_until_parked();
        let handle = futures::executor::block_on(open).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_accessibility_activation();

        let draw_nodes = |visual: &mut gpui::VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                crate::ui::a11y_nodes(window)
            })
        };

        // 1. Checking with 0 waiting files: progress bar + enabled Quit, no waiting status.
        let nodes = draw_nodes(&mut visual);
        assert!(
            nodes
                .values()
                .any(|n| n["aria"]["role"] == "ProgressIndicator")
        );
        let quit_btn = nodes
            .values()
            .find(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == "Quit")
            .expect("Quit button");
        assert!(quit_btn["aria"]["on_action"].to_string().contains("Click"));
        assert!(!nodes.values().any(|n| n["aria"]["role"] == "Status"));

        // 2. Checking with 2 waiting files: Status node names waiting count.
        visual.update(|_, cx| {
            cx.global_mut::<Workspace>()
                .startup
                .held
                .push_back(Activation::Open(vec![
                    PathBuf::from("a.pdf"),
                    PathBuf::from("b.pdf"),
                ]));
            cx.refresh_windows();
        });
        let nodes = draw_nodes(&mut visual);
        assert!(
            nodes.values().any(|n| {
                n["aria"]["role"] == "Status"
                    && n["aria"]["label"].as_str().is_some_and(|s| s.contains("2"))
            }),
            "expected waiting-files Status node: {nodes:?}"
        );

        // 3. Confirm Quit: Cancel + danger Quit buttons.
        visual.update(|_, cx| {
            cx.global_mut::<Workspace>().startup.phase = StartupPhase::Checking(true);
            cx.refresh_windows();
        });
        let nodes = draw_nodes(&mut visual);
        assert!(
            nodes
                .values()
                .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == "Cancel")
        );
        assert!(
            nodes
                .values()
                .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == "Quit")
        );

        // 4. Stopping: Quit button disabled (no Click action).
        visual.update(|_, cx| {
            cx.global_mut::<Workspace>().startup.phase = StartupPhase::Stopping;
            cx.refresh_windows();
        });
        let nodes = draw_nodes(&mut visual);
        let quit_btn = nodes
            .values()
            .find(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == "Quit")
            .expect("disabled Quit button");
        assert!(
            !quit_btn["aria"]["on_action"].to_string().contains("Click"),
            "Quit must be disabled while Stopping: {quit_btn:?}"
        );

        // 5. Failed: Close button, no Retry button.
        visual.update(|_, cx| {
            cx.global_mut::<Workspace>().startup.phase =
                StartupPhase::Failed("Profile folder is read-only.".into());
            cx.refresh_windows();
        });
        let nodes = draw_nodes(&mut visual);
        assert!(
            nodes
                .values()
                .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == "Close")
        );
        assert!(
            !nodes
                .values()
                .any(|n| n["aria"]["label"].as_str() == Some("Retry"))
        );
    }
}
