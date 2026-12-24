//! The history file has one writer. Preserve request order across opens, settled
//! reading positions and Clear History, and publish a read-only view to the UI.
use super::{App, Path, PathBuf, ReadingView, Recent, Session, oneshot};
use crate::workspace::recent::{Entry, LIMIT};
use futures::{FutureExt, StreamExt, channel::mpsc, future::Fuse};
use std::{collections::HashSet, sync::Arc};

enum Request {
    Opened(PathBuf),
    Position(PathBuf, ReadingView),
    /// A recent file chosen, in a new tab or in the one in front.
    Select(PathBuf, bool),
    Remove(PathBuf),
    Reload,
    Clear,
    Flush(oneshot::Sender<()>),
}

enum Update {
    Entries {
        entries: Arc<[Entry]>,
        load_failed: bool,
    },
    Open(PathBuf, bool),
    Error(&'static str, Option<PathBuf>),
}

pub(super) struct History {
    entries: Arc<[Entry]>,
    load_failed: bool,
    requests: mpsc::UnboundedSender<Request>,
}

impl History {
    pub(super) fn start(mut recent: Recent, cx: &mut App) -> Self {
        let entries = Arc::from(recent.entries());
        let load_failed = recent.load_failed();
        let (requests, mut jobs) = mpsc::unbounded();
        let (updates, mut results) = mpsc::unbounded();
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                let publish = |r: &Recent| {
                    let _ = updates.unbounded_send(Update::Entries {
                        entries: Arc::from(r.entries()),
                        load_failed: r.load_failed(),
                    });
                };
                // A network folder can stall a stat indefinitely. Keep the history writer
                // available, and drop the scan's result on Clear or a successful reload.
                let scan = |recent: &Recent, pending: &mut HashSet<String>| {
                    let paths: Vec<_> = recent
                        .entries()
                        .iter()
                        .take(LIMIT)
                        .map(|entry| entry.original_path.clone())
                        .collect();
                    *pending = paths.iter().cloned().collect();
                    executor
                        .spawn(async move {
                            paths
                                .into_iter()
                                .filter(|path| !Path::new(path).is_file())
                                .collect::<Vec<_>>()
                        })
                        .fuse()
                };
                let mut pending = HashSet::new();
                let mut availability = scan(&recent, &mut pending);
                loop {
                    let job = futures::select_biased! {
                        job = jobs.next() => job,
                        missing = availability => {
                            let mut changed = false;
                            for path in missing {
                                changed |= pending.remove(&path) && recent.mark_unavailable(&path);
                            }
                            pending.clear();
                            if changed {
                                publish(&recent);
                            }
                            continue;
                        }
                    };
                    let Some(job) = job else { break };
                    match job {
                        Request::Opened(path) => match recent.opened(&path) {
                            Ok(true) => {
                                // This open is newer evidence than the in-flight scan.
                                pending.remove(path.to_string_lossy().as_ref());
                            }
                            Ok(false) => continue,
                            Err(error) => {
                                stderr_line!("Cannot update recent files: {error}");
                                continue;
                            }
                        },
                        Request::Position(path, view) => match recent.remember(&path, view) {
                            Ok(false) => continue,
                            Ok(true) => {}
                            Err(error) => {
                                stderr_line!("Cannot save recent reading position: {error}")
                            }
                        },
                        Request::Select(path, new_tab) => {
                            // A native menu can outlive a reorder or a clear.
                            if !recent
                                .entries()
                                .iter()
                                .any(|e| Path::new(&e.original_path) == path)
                            {
                                continue;
                            }
                            let action = match recent.remove_missing(&path) {
                                Ok(false) => Update::Open(path, new_tab),
                                Ok(true) => {
                                    publish(&recent);
                                    Update::Error("errors.recent.notFoundDescription", Some(path))
                                }
                                Err(error) => {
                                    stderr_line!(
                                        "Cannot remove missing recent file {}: {error}",
                                        path.display()
                                    );
                                    Update::Error("errors.recent.remove", Some(path))
                                }
                            };
                            let _ = updates.unbounded_send(action);
                            continue;
                        }
                        Request::Remove(path) => {
                            if let Err(error) = recent.remove(&path) {
                                stderr_line!(
                                    "Cannot remove recent file {}: {error}",
                                    path.display()
                                );
                                let _ = updates.unbounded_send(Update::Error(
                                    "errors.recent.remove",
                                    Some(path),
                                ));
                                continue;
                            }
                        }
                        Request::Reload => {
                            if recent.reload().is_ok() {
                                availability = scan(&recent, &mut pending);
                            }
                        }
                        Request::Clear => {
                            if recent.clear().is_err() {
                                let _ = updates
                                    .unbounded_send(Update::Error("errors.recent.clear", None));
                                continue;
                            }
                            availability = Fuse::terminated();
                            pending.clear();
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
                    Update::Entries {
                        entries,
                        load_failed,
                    } => {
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
                            || history.load_failed != load_failed
                            || history
                                .entries
                                .iter()
                                .zip(entries.iter())
                                .any(|(a, b)| a.unavailable != b.unavailable);
                        history.entries = entries;
                        history.load_failed = load_failed;
                        if changed {
                            crate::shell::menus(cx);
                        }
                        if redraw {
                            cx.refresh_windows();
                        }
                    }
                    Update::Open(path, false) => crate::application::submit(vec![path], cx),
                    Update::Open(path, true) => crate::application::submit_in_new_tab(path, cx),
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
        Self {
            entries,
            load_failed,
            requests,
        }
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
    enqueue(Request::Select(path, false), cx);
}

pub fn open_recent_in_new_tab(path: PathBuf, cx: &App) {
    enqueue(Request::Select(path, true), cx);
}

pub fn clear_recent(cx: &App) {
    enqueue(Request::Clear, cx);
}

pub fn remove_recent(path: PathBuf, cx: &App) {
    enqueue(Request::Remove(path), cx);
}

pub fn retry_recent(cx: &App) {
    enqueue(Request::Reload, cx);
}

pub fn recent_load_failed(cx: &App) -> bool {
    cx.try_global::<Session>()
        .is_some_and(|session| session.recent.load_failed)
}

pub fn reading_view(path: &Path, cx: &App) -> Option<ReadingView> {
    Recent::view(&reading_views(cx)?, path)
}

/// The entries whose reading positions an open returns to, if the user wants that.
pub fn reading_views(cx: &App) -> Option<Arc<[Entry]>> {
    cx.global::<crate::shell::settings::Settings>()
        .active
        .remember_view
        .then(|| cx.global::<Session>().recent.entries.clone())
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
