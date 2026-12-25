//! The small window of a start that takes long.
//!
//! The first start after an update can copy and compare gigabytes of the user's work before there is
//! a window. `begin` therefore starts the app a second time with `ARGUMENT` when the preparation has
//! run for `PATIENCE`, writes the progress to that process and ends it with `end`, when the first
//! window is there. That process only shows a window: it claims no profile and writes nothing, and
//! it ends by itself when its input closes, as it does with the end of the app. Nothing here can
//! fail a start, and closing the window only hides it.
use crate::{
    shell::{
        settings::Settings,
        status::{Message as _, Voice},
        theme::Theme,
    },
    ui::{self, tokens},
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, relative, size,
};
use std::{
    io::{self, BufRead as _, Write as _},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

pub(crate) const ARGUMENT: &str = "--getting-ready";
/// Most starts are over by then, and a window that only flashes would be worse than none.
const PATIENCE: Duration = Duration::from_millis(700);
/// The window's content before the interface scale.
const SIZE: (f32, f32) = (440., 210.);

/// What a long preparation does with the user's documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// Takes them over from EVB Viewer Next, which happens once.
    Copying,
    /// Compares unsaved work with the files it belongs to.
    Checking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Progress {
    work: Work,
    current: usize,
    total: usize,
}

impl Progress {
    fn line(self) -> String {
        let work = match self.work {
            Work::Copying => "copying",
            Work::Checking => "checking",
        };
        format!("{work} {} {}\n", self.current, self.total)
    }

    fn read(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        Some(Self {
            work: match words.next()? {
                "copying" => Work::Copying,
                "checking" => Work::Checking,
                _ => return None,
            },
            current: words.next()?.parse().ok()?,
            total: words.next()?.parse().ok()?,
        })
    }
}

#[derive(Default)]
struct State {
    progress: Option<Progress>,
    /// The documents are ready, so a window that is not there yet would come too late.
    prepared: bool,
    over: bool,
    shown: Option<Child>,
}

struct Start {
    state: Mutex<State>,
    changed: Condvar,
}

static START: Start = Start::new();

/// Called once, by the process that owns the profile.
pub(super) fn begin() {
    let _ = thread::Builder::new()
        .name("getting-ready".into())
        .spawn(|| {
            START.watch(PATIENCE, || {
                let mut command = Command::new(std::env::current_exe()?);
                command.arg(ARGUMENT);
                Ok(command)
            });
        });
}

/// The start now works on document `current` of `total`.
pub(crate) fn document(work: Work, current: usize, total: usize) {
    START.tell(Progress {
        work,
        current,
        total,
    });
}

/// What can take long is done. A window that is already there stays until `end`.
pub(crate) fn prepared() {
    START.change(|state| state.prepared = true);
}

/// The first window is there, or a message that says why there will be none. Does not wait.
pub(crate) fn end() {
    START.end();
}

impl Start {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                progress: None,
                prepared: false,
                over: false,
                shown: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.lock());
        self.changed.notify_all();
    }

    fn tell(&self, progress: Progress) {
        self.change(|state| state.progress = Some(progress));
    }

    fn end(&self) {
        self.change(|state| {
            state.over = true;
            if let Some(shown) = &mut state.shown {
                let _ = shown.kill();
            }
        });
    }

    /// Runs on a thread of its own until the start is over. A second process that does not start,
    /// does not read or ends early is left alone.
    fn watch(&self, patience: Duration, command: impl FnOnce() -> io::Result<Command>) {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.lock(), patience, |state| {
                !state.over && !state.prepared
            })
            .unwrap_or_else(PoisonError::into_inner);
        if state.over || state.prepared {
            return;
        }
        // Under the lock, so that `end` cannot miss a process that is just starting.
        let started = command().and_then(|mut command| {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        });
        let mut input = match started {
            Ok(mut child) => {
                let input = child.stdin.take();
                state.shown = Some(child);
                input
            }
            Err(error) => {
                log::warn!("no window tells about a long start: {error}");
                return;
            }
        };
        let mut told = None;
        while !state.over {
            if state.progress != told {
                told = state.progress;
                drop(state);
                // Without the lock: a process that hangs may not hold the start.
                if let (Some(pipe), Some(progress)) = (&mut input, told)
                    && pipe.write_all(progress.line().as_bytes()).is_err()
                {
                    input = None;
                }
                state = self.lock();
                continue;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let shown = state.shown.take();
        drop(state);
        drop(input);
        if let Some(mut shown) = shown {
            let _ = shown.wait();
        }
    }
}

/// `ARGUMENT`: the process with the window.
pub(crate) fn run() {
    let (tx, mut lines) = mpsc::unbounded();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if let Some(progress) = Progress::read(&line) {
                let _ = tx.unbounded_send(progress);
            }
        }
        // The app has its window, or it is gone. The window here may still be opening.
        std::process::exit(0);
    });
    let settings = Settings::only_read(&settings_file());
    // Neither needs the driver of the graphics card nor can fail with it.
    #[cfg(windows)]
    gpui_platform_windows::graphics_fallback::draw_in_software();
    #[cfg(target_os = "macos")]
    super::match_stable_font_smoothing();
    let app = gpui_platform::application().with_assets(ui::Assets);
    // The app itself has the Dock icon and the menu bar.
    #[cfg(target_os = "macos")]
    let app = app.with_windowing(gpui::WindowingRequest::Headless);
    // macOS can hand files to any process of the bundle. Started with them, the app passes them on.
    #[cfg(target_os = "macos")]
    app.on_open_urls(|urls| {
        let files: Vec<_> = urls.iter().filter_map(|url| super::file_url(url)).collect();
        if let (false, Ok(app)) = (files.is_empty(), std::env::current_exe()) {
            let _ = Command::new(app).args(files).spawn();
        }
    });
    app.run(move |cx| {
        if crate::version::is_packaged() {
            // One taskbar button for this window and the app's.
            cx.set_app_identity(
                crate::version::Identity::THIS_BUILD.bundle_id(),
                crate::version::product_name(),
            );
        }
        let scale = settings.active.scale();
        cx.set_global(settings);
        ui::install(cx);
        ui::motion::follow_system(cx);
        ui::contrast::follow_system(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(SIZE.0 * scale), px(SIZE.1 * scale)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(crate::version::product_name().into()),
                ..Default::default()
            }),
            // An active accessory could keep the app behind it on macOS.
            focus: cfg!(not(target_os = "macos")),
            is_resizable: false,
            app_id: Some(crate::version::Identity::THIS_BUILD.package_name().into()),
            ..Default::default()
        };
        let view = cx.new(|_| GettingReady::default());
        let content = view.clone();
        let window = cx.open_window(options, |window, cx| {
            cx.new(|cx| ui::root(content, window, cx))
        });
        cx.spawn(async move |cx| {
            if window.await.is_err() {
                cx.update(|cx| cx.quit());
                return;
            }
            #[cfg(target_os = "macos")]
            show_behind_no_other_app();
            while let Some(progress) = lines.next().await {
                view.update(cx, |view, cx| view.tell(progress, cx));
            }
        })
        .detach();
        #[cfg(windows)]
        cx.spawn(async move |cx| {
            loop {
                let_the_app_come_forward();
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }
        })
        .detach();
    });
}

/// The settings that the app will start with. They can still be on their way from EVB Viewer Next.
fn settings_file() -> PathBuf {
    let own = super::profile_root()
        .unwrap_or_default()
        .join("settings.json");
    if own.exists() || crate::version::Identity::THIS_BUILD != crate::version::Identity::Stable {
        return own;
    }
    crate::store::installed::next::next_profile()
        .map(|next| next.join("settings.json"))
        .ok()
        .filter(|settings| settings.exists())
        .unwrap_or(own)
}

/// A window of an app that is not active opens behind the active one otherwise.
#[cfg(target_os = "macos")]
fn show_behind_no_other_app() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    if let Some(main) = MainThreadMarker::new() {
        for window in NSApplication::sharedApplication(main).windows() {
            window.orderFrontRegardless();
        }
    }
}

/// Windows lets only the process in front say which window comes next. While that is this one, the
/// app could not bring its own window forward. The right ends with the user's next input.
#[cfg(windows)]
fn let_the_app_come_forward() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    // SAFETY: takes a number and fails harmlessly while another process is in front.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

#[derive(Default)]
struct GettingReady {
    progress: Option<Progress>,
    copied: bool,
}

impl GettingReady {
    fn tell(&mut self, progress: Progress, cx: &mut Context<Self>) {
        self.copied |= progress.work == Work::Copying;
        self.progress = Some(progress);
        cx.notify();
    }
}

impl Render for GettingReady {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &cx.global::<Settings>().active;
        let theme = Theme::new(settings.dark);
        let scale = settings.scale();
        let pad = |value: f32| px(value * scale);
        let strings = &settings.strings;
        let title = strings.text("startup.title").to_owned();
        let count = self.progress.map_or_else(String::new, |progress| {
            strings
                .text(match progress.work {
                    Work::Copying => "startup.copying",
                    Work::Checking => "startup.checking",
                })
                .replace("{current}", &strings.format_uint(progress.current as u64))
                .replace("{total}", &strings.format_uint(progress.total as u64))
        });
        let once = self.copied.then(|| strings.text("startup.once").to_owned());
        let hint = strings.text("startup.closeHint").to_owned();
        let small = || div().text_size(pad(tokens::TEXT_SIZE_BODY_SM));
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(pad(tokens::SPACE_9XL))
            .px(pad(tokens::SPACE_16XL))
            .bg(theme.chrome)
            .text_color(theme.text)
            .line_height(relative(tokens::LINE_HEIGHT_SNUG))
            .child(
                div()
                    .id("getting-ready-title")
                    .debug_selector(|| "getting-ready-title".into())
                    .message(Voice::Status, title.clone())
                    .text_size(pad(tokens::TEXT_SIZE_TITLE_MD))
                    .text_color(theme.strong)
                    .child(title.clone()),
            )
            // One large document can take most of the time, so the bar never stands still.
            .child(ui::ProgressBar::new("getting-ready-progress", title))
            .child(
                small()
                    .id("getting-ready-count")
                    .message(Voice::Quiet, count.clone())
                    // Keeps its line, so that nothing moves when the first count comes.
                    .min_h(pad(tokens::TEXT_SIZE_BODY_SM * tokens::LINE_HEIGHT_SNUG))
                    .child(count),
            )
            .children(once.map(|once| {
                small()
                    .id("getting-ready-once")
                    .message(Voice::Status, once.clone())
                    .text_color(theme.muted)
                    .child(once)
            }))
            .child(
                small()
                    .id("getting-ready-hint")
                    .debug_selector(|| "getting-ready-hint".into())
                    .message(Voice::Status, hint.clone())
                    .text_color(theme.muted)
                    .child(hint),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{LANGUAGES, Strings};
    use std::{
        path::Path,
        sync::{Arc, mpsc::channel},
    };

    const SOON: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(20);

    fn start() -> Arc<Start> {
        Arc::new(Start::new())
    }

    /// Runs `watch` with `command` and tells when it has returned.
    fn watch(
        start: &Arc<Start>,
        patience: Duration,
        command: impl FnOnce() -> io::Result<Command> + Send + 'static,
    ) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = channel();
        let start = start.clone();
        thread::spawn(move || {
            start.watch(patience, command);
            let _ = tx.send(());
        });
        rx
    }

    #[test]
    fn a_start_that_is_ready_in_time_shows_no_second_window() {
        for ready in [Start::end as fn(&Start), |start: &Start| {
            start.change(|state| state.prepared = true)
        }] {
            let start = start();
            let returned = watch(&start, LONG, || panic!("nothing may be started"));
            ready(&start);
            returned.recv_timeout(LONG).unwrap();
            assert!(start.lock().shown.is_none());
        }
    }

    #[test]
    fn a_second_process_that_cannot_start_changes_nothing() {
        let start = start();
        watch(&start, SOON, || Err(io::ErrorKind::NotFound.into()))
            .recv_timeout(LONG)
            .unwrap();
        start.tell(Progress {
            work: Work::Checking,
            current: 1,
            total: 2,
        });
        start.end();
    }

    #[cfg(unix)]
    use std::time::Instant;

    #[cfg(unix)]
    #[test]
    fn progress_reaches_the_second_process_and_the_first_window_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let heard = dir.path().join("heard");
        let start = start();
        let out = heard.clone();
        let returned = watch(&start, SOON, move || {
            let mut command = Command::new("sh");
            // Never ends by itself, not even when its input closes.
            command
                .args([
                    "-c",
                    "while read line; do echo \"$line\" >> \"$0\"; done; sleep 600",
                ])
                .arg(out);
            Ok(command)
        });
        let expect = |text: &str| {
            let since = Instant::now();
            while std::fs::read_to_string(&heard).unwrap_or_default() != text {
                assert!(since.elapsed() < LONG, "never heard {text:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let progress = |work, current| Progress {
            work,
            current,
            total: 3,
        };
        start.tell(progress(Work::Copying, 1));
        expect("copying 1 3\n");
        // The documents are ready, but the app has no window yet.
        start.change(|state| state.prepared = true);
        start.tell(progress(Work::Checking, 2));
        expect("copying 1 3\nchecking 2 3\n");
        let ended = Instant::now();
        start.end();
        returned.recv_timeout(LONG).unwrap();
        assert!(ended.elapsed() < LONG);
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_window_and_one_that_hangs_do_not_hold_the_start() {
        for script in ["exit 0", "kill -STOP $$"] {
            let start = start();
            let returned = watch(&start, SOON, move || {
                let mut command = Command::new("sh");
                command.args(["-c", script]);
                Ok(command)
            });
            let since = Instant::now();
            while start.lock().shown.is_none() {
                assert!(since.elapsed() < LONG);
                thread::sleep(Duration::from_millis(5));
            }
            for current in 0..20_000 {
                start.tell(Progress {
                    work: Work::Checking,
                    current,
                    total: 20_000,
                });
            }
            start.end();
            returned.recv_timeout(LONG).unwrap();
        }
    }

    #[test]
    fn a_line_says_the_same_on_both_sides() {
        for work in [Work::Copying, Work::Checking] {
            let progress = Progress {
                work,
                current: 3,
                total: 12,
            };
            assert_eq!(Progress::read(&progress.line()), Some(progress));
        }
        for strange in ["", "copying", "copying 1", "copying a b", "other 1 2"] {
            assert_eq!(Progress::read(strange), None);
        }
    }

    #[gpui::test]
    fn every_language_shows_and_names_all_of_it_in_the_window(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            ui::install(cx);
        });
        for (language, (code, _)) in LANGUAGES.iter().enumerate() {
            cx.update(|cx| {
                cx.global_mut::<Settings>().active.strings = Strings::new(language);
            });
            let mut view = None;
            let window = cx.open_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                let content = cx.new(|_| GettingReady::default());
                view = Some(content.clone());
                ui::root(content, window, cx)
            });
            let view = view.unwrap();
            let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
            cx.simulate_accessibility_activation();
            view.update(&mut cx, |view, cx| {
                view.tell(
                    Progress {
                        work: Work::Copying,
                        current: 2,
                        total: 7,
                    },
                    cx,
                );
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let nodes = cx.update(|window, _| ui::a11y_nodes(window));
            let mut said: Vec<_> = nodes
                .values()
                .filter(|node| node["aria"]["role"] == "Status")
                .filter_map(|node| node["aria"]["label"].as_str())
                .collect();
            said.sort_unstable();
            said.dedup();
            assert_eq!(said.len(), 4, "{code}: {said:?}");
            assert!(
                said.iter()
                    .all(|text| !text.contains("startup.") && !text.contains('{')),
                "{code}: {said:?}"
            );
            assert!(
                said.iter()
                    .any(|text| text.contains('2') && text.contains('7')),
                "{code}: {said:?}"
            );
            // The last line ends inside the window, also with the longest texts.
            let hint = cx.debug_bounds("getting-ready-hint").unwrap();
            let title = cx.debug_bounds("getting-ready-title").unwrap();
            assert!(
                title.top() >= px(0.) && hint.bottom() <= px(SIZE.1),
                "{code}: {title:?} {hint:?}"
            );
        }
    }

    #[test]
    fn the_settings_are_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, r#"{"version":1,"locale":"de","theme":"dark"}"#).unwrap();
        let settings = Settings::only_read(&file);
        assert!(settings.active.dark);
        assert_eq!(
            settings.active.strings.language,
            crate::shell::catalog::language("de")
        );
        // The app moves a damaged file away and says so. This process may not.
        std::fs::write(&file, "{").unwrap();
        assert!(!Settings::only_read(&file).active.dark);
        assert_eq!(std::fs::read(&file).unwrap(), b"{");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(!Settings::only_read(Path::new("missing")).active.dark);
    }
}
