//! One owner for desktop activation, from process startup through the last
//! window. The OS can send URLs before GPUI's launch callback. A batch keeps
//! invocation order among ready items and skips past slow probes after 1.5 s.
pub mod grant;
mod instance;
pub(crate) mod update;

use crate::{
    engine::Error,
    field,
    shell::settings::Settings,
    viewport::{Opened, Options, Viewer},
};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{
    App, AppContext, AsyncApp, Bounds, Global, TitlebarOptions, WindowBounds, WindowHandle,
    WindowOptions, px, size,
};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_FILES: usize = 64;
const PARALLEL: usize = 4;
const FIRST_BATCH_BUDGET: Duration = Duration::from_millis(1500);

enum Activation {
    Urls(Vec<String>),
    Reopen,
}

fn file_url(value: &str) -> Option<PathBuf> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "file"
        || url.host_str().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.to_file_path().ok().filter(|path| path.is_absolute())
}

/// Resolve relative paths in the launching process, before any forwarding.
/// In particular, do not trim a name or reinterpret a value as an option.
pub fn argument(value: OsString, cwd: &Path) -> PathBuf {
    if let Some(text) = value.to_str()
        && text
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return file_url(text).unwrap_or_default();
    }
    if value.is_empty() {
        return PathBuf::new();
    }
    cwd.join(value)
}

struct Request<T> {
    id: u64,
    path: PathBuf,
    started: bool,
    skippable: bool,
    result: Option<T>,
}

struct Queue<T> {
    next: u64,
    // Cancellation retires delivery immediately. Count any still-running
    // probes until their worker actually returns.
    active: usize,
    items: VecDeque<Request<T>>,
}

impl<T> Queue<T> {
    fn enqueue(&mut self, paths: Vec<PathBuf>) -> Option<u64> {
        if self.items.len() + paths.len() > MAX_FILES {
            return None;
        }
        for path in paths {
            if self.items.iter().any(|p| p.path == path) {
                continue;
            }
            self.next += 1;
            self.items.push_back(Request {
                id: self.next,
                path,
                started: false,
                skippable: false,
                result: None,
            });
        }
        Some(self.next)
    }

    fn start(&mut self) -> Vec<(u64, PathBuf)> {
        let occupied = self.active + self.items.iter().filter(|r| r.result.is_some()).count();
        self.items
            .iter_mut()
            .filter(|r| !r.started)
            .take(PARALLEL.saturating_sub(occupied))
            .map(|request| {
                request.started = true;
                self.active += 1;
                (request.id, request.path.clone())
            })
            .collect()
    }

    fn ready(&mut self) -> Option<(PathBuf, T)> {
        let index = self
            .items
            .iter()
            .position(|r| !r.skippable || r.result.is_some())?;
        let result = self.items[index].result.take()?;
        Some((self.items.remove(index)?.path, result))
    }

    fn expire(&mut self, through: u64) {
        for item in &mut self.items {
            if item.id <= through {
                item.skippable = true;
            }
        }
    }

    fn complete(&mut self, id: u64, result: T) {
        self.active -= 1;
        if let Some(request) = self.items.iter_mut().find(|r| r.id == id) {
            request.result = Some(result);
        }
    }
}

struct Workspace {
    queue: Queue<Result<Opened, Error>>,
    initial_frame: Option<oneshot::Sender<()>>,
    presenting: bool,
    options: Options,
    size: (f32, f32),
    _owner: Option<instance::Instance>,
}
impl Global for Workspace {}

pub fn pending(cx: &App) -> usize {
    cx.global::<Workspace>().queue.items.len()
}

pub fn cancel(cx: &mut App) {
    cx.global_mut::<Workspace>().queue.items.clear();
    cx.refresh_windows();
}

pub fn submit(paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
        return;
    }
    // An activation which arrives during revalidation wins over an update.
    // Do not acknowledge a forwarded open only to quit before presenting it.
    update::interrupt_install(cx);
    let Some(last) = cx.global_mut::<Workspace>().queue.enqueue(paths) else {
        cx.defer(|cx| show_error("errors.file.open", None, cx));
        return;
    };
    let deadline = cx.background_executor().timer(FIRST_BATCH_BUDGET);
    cx.spawn(async move |cx| {
        deadline.await;
        cx.update(|cx| {
            let queue = &mut cx.global_mut::<Workspace>().queue;
            if queue.items.iter().any(|item| item.id <= last) {
                queue.expire(last);
                pump(cx);
            }
        });
    })
    .detach();
    pump(cx);
}

fn supported(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .trim_end();
    ["pdf", "djvu", "djv"]
        .iter()
        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
}

fn pump(cx: &mut App) {
    let workspace = cx.global_mut::<Workspace>();
    let tasks = workspace.queue.start();
    for (id, path) in tasks {
        let task = cx.background_executor().spawn(async move {
            if !supported(&path) {
                return Err(Error::new("file-type", "Unsupported document type"));
            }
            Opened::open(path, None)
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                cx.global_mut::<Workspace>().queue.complete(id, result);
                pump(cx);
            });
        })
        .detach();
    }
    cx.refresh_windows();
    let workspace = cx.global_mut::<Workspace>();
    if workspace.presenting {
        if workspace
            .queue
            .items
            .front()
            .is_some_and(|r| r.skippable || r.result.is_some())
            && let Some(ready) = workspace.initial_frame.take()
        {
            let _ = ready.send(());
        }
        return;
    }
    if let Some((path, result)) = workspace.queue.ready() {
        workspace.presenting = true;
        cx.spawn(async move |cx| {
            match result {
                Ok(opened) => present(opened, cx).await,
                Err(_) => cx.update(|cx| show_error("errors.file.open", Some(path), cx)),
            }
            cx.update(|cx| {
                cx.global_mut::<Workspace>().presenting = false;
                pump(cx);
            });
        })
        .detach();
    }
}

fn readers(cx: &App) -> impl Iterator<Item = WindowHandle<Viewer>> + use<> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Viewer>())
}

fn show_error(key: &'static str, path: Option<PathBuf>, cx: &mut App) {
    if let Some(handle) = cx
        .active_window()
        .and_then(|w| w.downcast::<Viewer>())
        .or_else(|| readers(cx).next())
    {
        let _ = handle.update(cx, |viewer, _, cx| viewer.open_error(key, path, cx));
    }
}

async fn present(opened: Opened, cx: &mut AsyncApp) {
    // A duplicate activation focuses the existing document, including its
    // untouched selection, draft and history. A second document never replaces
    // the first. M14 can move these independent owners into tabs.
    let choice = cx.update(|cx| {
        let mut blank = None;
        for window in readers(cx) {
            let Ok(reader) = window.read(cx) else {
                continue;
            };
            if reader.displays(&opened) {
                return Some((window, true));
            }
            if reader.vacant() {
                blank = Some((window, false));
            }
        }
        blank
    });
    if let Some((window, duplicate)) = choice {
        let _ = window.update(cx, |reader, window, cx| {
            if !duplicate {
                reader.accept(opened, cx);
            }
            window.activate_window();
            cx.notify();
        });
    } else {
        let options = cx.update(|cx| cx.global::<Workspace>().options.clone());
        create_window(options, Some(Ok(opened)), cx).await;
    }
}

async fn create_window(
    options: Options,
    initial: Option<Result<Opened, Error>>,
    cx: &mut AsyncApp,
) {
    let window = cx.update(|cx| {
        let (width, height) = cx.global::<Workspace>().size;
        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width), px(height)),
                cx,
            ))),
            window_min_size: Some(size(px(440.), px(280.))),
            titlebar: Some(TitlebarOptions {
                title: Some(crate::version::product_name().into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        cx.open_window(window_options, |window, cx| {
            cx.new(|cx| Viewer::new(options, initial, window, cx))
        })
    });
    if let Err(error) = window.await {
        eprintln!("evb-viewer-next: cannot open a window: {error}");
        cx.update(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            } else {
                show_error("errors.file.open", None, cx);
            }
        });
    }
}

/// One per-user location for the instance lock, settings and native store.
pub fn profile_root() -> std::io::Result<PathBuf> {
    dirs::config_dir()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(crate::version::product_name()))
        .ok_or_else(|| std::io::Error::other("missing configuration folder"))
}

pub fn run(
    mut options: Options,
    window_size: (f32, f32),
    mut paths: Vec<PathBuf>,
) -> std::io::Result<()> {
    let (mut tx, mut rx) = mpsc::channel(16);
    // The M07 pilot is a measurement child too: it never claims the user's profile.
    let diagnostic = options.pilot
        || options.log.is_some()
        || options.edits.is_some()
        || !options.script.is_empty();
    let mut profile = None;
    let mut owner = None;
    if !diagnostic {
        let dir = profile_root()?;
        let Some(instance) = instance::Instance::claim(&dir, &paths, tx.clone())? else {
            return Ok(());
        };
        profile = Some(dir);
        owner = Some(instance);
    }
    let settings = Settings::load(profile.as_deref());
    let updates = match update::start(profile, &settings) {
        Some(evb_desktop::updates::Launch::YieldToInstaller) => return Ok(()),
        Some(evb_desktop::updates::Launch::Run(updates)) => Some(updates),
        None => None,
    };
    let app = gpui_platform::application();
    let mut reopen = tx.clone();
    app.on_open_urls(move |urls| {
        if tx.try_send(Activation::Urls(urls)).is_err() {
            eprintln!("open queue is full");
        }
    });
    app.on_reopen(move |_| {
        let _ = reopen.try_send(Activation::Reopen);
    });
    app.run(move |cx| {
        field::install(cx);
        cx.set_global(settings);
        if let Some(updates) = updates {
            update::install(updates, cx);
        }
        crate::shell::install(cx);
        // Xwayland can miss a redraw during mapping if an initial open fails
        // quickly and there are no tiles to follow. Resolve that first item
        // before presentation, within the same budget as any stalled batch.
        let (ready, first) = oneshot::channel();
        let wait = !diagnostic && !paths.is_empty() && paths.len() <= MAX_FILES;
        cx.set_global(Workspace {
            queue: Queue {
                next: 0,
                active: 0,
                items: VecDeque::new(),
            },
            initial_frame: wait.then_some(ready),
            presenting: true,
            options: options.clone(),
            size: window_size,
            _owner: owner,
        });
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if wait {
            submit(std::mem::take(&mut paths), cx);
        } else if diagnostic && !paths.is_empty() {
            options.file = Some(paths.remove(0));
        }
        let initial = options.file.clone().map(|path| {
            let edits = options.edits.clone();
            cx.background_executor()
                .spawn(async move { Opened::open(path, edits) })
        });
        cx.spawn(async move |cx| {
            let initial = if wait {
                let _ = first.await;
                cx.update(|cx| cx.global_mut::<Workspace>().queue.ready())
                    .map(|(path, result)| {
                        options.file = Some(path);
                        result
                    })
            } else if let Some(task) = initial {
                Some(task.await)
            } else {
                None
            };
            create_window(options, initial, cx).await;
            cx.update(|cx| {
                cx.global_mut::<Workspace>().presenting = false;
                pump(cx);
            });
            if !paths.is_empty() {
                cx.update(|cx| submit(paths, cx));
            }
            while let Some(event) = rx.next().await {
                let paths = match event {
                    Activation::Urls(urls) => urls
                        .iter()
                        .map(|item| file_url(item).unwrap_or_default())
                        .collect(),
                    Activation::Reopen => Vec::new(),
                };
                cx.update(|cx| submit(paths, cx));
            }
        })
        .detach();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_probe_skips_once_then_delivers_once_without_stealing_other_grants() {
        let mut queue = Queue {
            next: 0,
            active: 0,
            items: VecDeque::new(),
        };
        let last = queue
            .enqueue(vec![
                "stall.pdf".into(),
                "ok.djvu".into(),
                "bad".into(),
                "ok.djvu".into(),
            ])
            .unwrap();
        assert_eq!(queue.start().len(), 3);
        queue.complete(3, "bad");
        queue.complete(2, "ok");
        assert!(queue.ready().is_none());
        queue.expire(last);
        assert_eq!(queue.ready().unwrap().1, "ok");
        assert_eq!(queue.ready().unwrap().1, "bad");
        assert!(queue.start().is_empty());
        queue.complete(1, "first");
        assert_eq!(queue.ready().unwrap().1, "first");
        assert!(queue.ready().is_none());
        queue.enqueue(vec!["cancel.pdf".into()]).unwrap();
        let id = queue.start()[0].0;
        queue.items.clear();
        queue.complete(id, "late");
        assert!(queue.ready().is_none());
        assert_eq!(queue.active, 0);
    }

    #[test]
    fn cancellation_cannot_oversubscribe_open_jobs_or_revive_an_abandoned_batch() {
        let mut queue = Queue {
            next: 0,
            active: 0,
            items: VecDeque::new(),
        };
        let files = (0..MAX_FILES)
            .map(|i| PathBuf::from(format!("{i}.pdf")))
            .collect();
        queue.enqueue(files).unwrap();
        assert!(queue.enqueue(vec!["excess.pdf".into()]).is_none());
        let original = queue.start();
        assert_eq!(original.len(), PARALLEL);
        // Completed probes held behind the first one still own a session.
        queue.complete(original[1].0, 42);
        assert!(queue.start().is_empty());
        queue.items.clear();
        queue
            .enqueue(vec!["new.pdf".into(), "another.pdf".into()])
            .unwrap();
        let next = queue.start();
        assert_eq!(next.len(), 1);
        queue.complete(original[0].0, 1);
        assert!(queue.ready().is_none());
        assert_eq!(queue.start().len(), 1);
        queue.complete(next[0].0, 2);
        assert_eq!(queue.ready().unwrap(), (PathBuf::from("new.pdf"), 2));
    }

    #[test]
    fn invocation_spelling_is_preserved_and_remote_urls_are_not_local_grants() {
        let cwd = std::env::current_dir().unwrap();
        let path = cwd.join("a #1 ܫ.pdf ");
        assert_eq!(argument("a #1 ܫ.pdf ".into(), &cwd), path);
        assert_eq!(
            argument(
                url::Url::from_file_path(&path).unwrap().as_str().into(),
                &cwd
            ),
            path
        );
        assert!(file_url("https://example.com/a.pdf").is_none());
        assert!(file_url("file://example.com/a.pdf").is_none());
        assert!(file_url("file:///a.pdf?q=1").is_none());
    }
}
