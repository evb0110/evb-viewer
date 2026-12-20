//! The history file has one writer. Preserve request order across opens, settled
//! reading positions and Clear History, and publish a read-only view to the UI.
use super::{App, Path, PathBuf, ReadingView, Recent, Session, oneshot};
use crate::workspace::recent::{Entry, LIMIT};
use futures::{StreamExt, channel::mpsc};
use std::sync::Arc;

enum Request {
    Opened(PathBuf),
    Position(PathBuf, ReadingView),
    Select(PathBuf),
    Clear,
    Flush(oneshot::Sender<()>),
}

enum Update {
    Entries(Arc<[Entry]>),
    Open(PathBuf),
    Error(&'static str, Option<PathBuf>),
}

pub(super) struct History {
    entries: Arc<[Entry]>,
    requests: mpsc::UnboundedSender<Request>,
}

impl History {
    pub(super) fn start(mut recent: Recent, cx: &mut App) -> Self {
        let entries = Arc::from(recent.entries());
        let (requests, mut jobs) = mpsc::unbounded();
        let (updates, mut results) = mpsc::unbounded();
        cx.background_executor()
            .spawn(async move {
                let publish = |r: &Recent| {
                    let _ = updates.unbounded_send(Update::Entries(Arc::from(r.entries())));
                };
                recent.check_availability();
                publish(&recent);
                while let Some(job) = jobs.next().await {
                    match job {
                        Request::Opened(path) => {
                            if let Err(error) = recent.opened(&path) {
                                eprintln!("Cannot update recent files: {error}");
                            }
                        }
                        Request::Position(path, view) => match recent.remember(&path, view) {
                            Ok(false) => continue,
                            Ok(true) => {}
                            Err(error) => eprintln!("Cannot save recent reading position: {error}"),
                        },
                        Request::Select(path) => {
                            // A native menu can outlive a reorder or a clear.
                            if !recent
                                .entries()
                                .iter()
                                .any(|e| Path::new(&e.original_path) == path)
                            {
                                continue;
                            }
                            let action = match recent.remove_missing(&path) {
                                Ok(false) => Update::Open(path),
                                Ok(true) => {
                                    publish(&recent);
                                    Update::Error("errors.recent.notFoundDescription", Some(path))
                                }
                                Err(_) => Update::Error("errors.recent.remove", Some(path)),
                            };
                            let _ = updates.unbounded_send(action);
                            continue;
                        }
                        Request::Clear => {
                            if recent.clear().is_err() {
                                let _ = updates
                                    .unbounded_send(Update::Error("errors.recent.clear", None));
                                continue;
                            }
                        }
                        Request::Flush(done) => {
                            let _ = done.send(());
                            break;
                        }
                    }
                    publish(&recent);
                }
            })
            .detach();
        cx.spawn(async move |cx| {
            while let Some(result) = results.next().await {
                cx.update(|cx| match result {
                    Update::Entries(entries) => {
                        let history = &mut cx.global_mut::<Session>().recent;
                        fn label(e: &Entry) -> (&str, &str) {
                            (&e.original_path, &e.file_name)
                        }
                        let changed = !history
                            .entries
                            .iter()
                            .map(label)
                            .eq(entries.iter().map(label));
                        let redraw = changed
                            || history
                                .entries
                                .iter()
                                .zip(entries.iter())
                                .any(|(a, b)| a.unavailable != b.unavailable);
                        history.entries = entries;
                        if changed {
                            crate::shell::menus(cx);
                        }
                        if redraw {
                            cx.refresh_windows();
                        }
                    }
                    Update::Open(path) => crate::application::submit(vec![path], cx),
                    Update::Error(key, path) => super::show_error(key, path, cx),
                })
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            let (tx, rx) = oneshot::channel();
            enqueue(Request::Flush(tx), cx);
            async move {
                let _ = rx.await;
            }
        })
        .detach();
        Self { entries, requests }
    }
}

fn enqueue(request: Request, cx: &App) {
    let session = cx.global::<Session>();
    if session.profile.is_some() {
        let _ = session.recent.requests.unbounded_send(request);
    }
}

pub fn recent_entries(cx: &App) -> &[Entry] {
    let Some(session) = cx.try_global::<Session>() else {
        return &[];
    };
    let entries = &session.recent.entries;
    &entries[..entries.len().min(LIMIT)]
}

pub fn recent_files(cx: &App) -> Vec<(String, PathBuf)> {
    recent_entries(cx)
        .iter()
        .map(|entry| (entry.file_name.clone(), PathBuf::from(&entry.original_path)))
        .collect()
}

pub fn opened_file(path: &Path, cx: &App) {
    enqueue(Request::Opened(path.to_owned()), cx);
}

pub fn open_recent(path: PathBuf, cx: &App) {
    enqueue(Request::Select(path), cx);
}

pub fn clear_recent(cx: &App) {
    enqueue(Request::Clear, cx);
}

pub fn reading_view(path: &Path, cx: &App) -> Option<ReadingView> {
    if !cx
        .global::<crate::shell::settings::Settings>()
        .active
        .remember_view
    {
        return None;
    }
    Recent::view(recent_entries(cx), path)
}

pub fn remember_view(path: &Path, view: ReadingView, cx: &App) {
    if cx
        .global::<crate::shell::settings::Settings>()
        .active
        .remember_view
    {
        enqueue(Request::Position(path.to_owned(), view), cx);
    }
}
