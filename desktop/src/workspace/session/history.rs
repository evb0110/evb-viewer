//! The history file has one writer. Preserve request order across opens, settled
//! reading positions and Clear History, and publish a read-only view to the UI.
use super::{App, Path, PathBuf, ReadingView, Recent, Session, oneshot};
use crate::jobs::files;
use crate::workspace::recent::{Availability, Entry, LIMIT, availability as look_up, is_missing};
use futures::{FutureExt, StreamExt, channel::mpsc, future::Fuse};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// How long removing the unavailable files waits for their drives. A file without an answer stays.
const CHECK_LIMIT: Duration = Duration::from_secs(3);

enum Request {
    Opened(PathBuf),
    /// Where the reader left the version of a file this store witness names.
    Position(PathBuf, String, ReadingView),
    /// A recent file was chosen and is gone.
    Missing(PathBuf),
    Remove(PathBuf),
    /// New answers for the files known as gone: remove those that still are.
    RemoveGone(HashMap<String, Availability>),
    RestoreRemoved,
    Reload,
    Clear,
    Flush(oneshot::Sender<()>),
    #[cfg(test)]
    Barrier(oneshot::Sender<()>),
}

enum Update {
    Entries {
        entries: Arc<[Entry]>,
        load_failed: bool,
    },
    Error(&'static str, Option<PathBuf>),
    /// Whether gone files were just removed and Undo can bring them back.
    CanRestore(bool),
    #[cfg(test)]
    Barrier(oneshot::Sender<()>),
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
                    let first = paths.first().map(PathBuf::from).unwrap_or_default();
                    files::run(first, &executor, move || {
                        paths
                            .into_iter()
                            .map(|path| {
                                let found = look_up(Path::new(&path));
                                (path, found)
                            })
                            .filter(|(_, found)| *found != Availability::Present)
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
                            for (path, found) in missing {
                                changed |= pending.remove(&path) && recent.mark(&path, found);
                            }
                            pending.clear();
                            if changed {
                                publish(&recent);
                            }
                            continue;
                        }
                    };
                    let Some(job) = job else { break };
                    // The list needs the size and time of these files, and its other changes wait here.
                    if let Request::Opened(path) | Request::Position(path, ..) = &job
                        && !files::answers(path, CHECK_LIMIT, &executor).await
                    {
                        continue;
                    }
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
                        Request::Position(path, left, view) => {
                            match recent.remember(&path, &left, view) {
                                Ok(false) => continue,
                                Ok(true) => {}
                                Err(error) => {
                                    stderr_line!("Cannot save recent reading position: {error}")
                                }
                            }
                        }
                        Request::Missing(path) => {
                            let answer = match recent.remove(&path) {
                                // Cleared or removed since the click.
                                Ok(false) => continue,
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
                            let _ = updates.unbounded_send(answer);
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
                        Request::RemoveGone(checked) => match recent.remove_gone(&checked) {
                            Ok(true) => {
                                let _ = updates.unbounded_send(Update::CanRestore(true));
                            }
                            Ok(false) => {}
                            Err(error) => {
                                stderr_line!("Cannot remove unavailable recent files: {error}");
                                let _ = updates
                                    .unbounded_send(Update::Error("errors.recent.remove", None));
                            }
                        },
                        Request::RestoreRemoved => {
                            if let Err(error) = recent.restore_removed() {
                                stderr_line!("Cannot restore recent files: {error}");
                                let _ = updates
                                    .unbounded_send(Update::Error("errors.recent.restore", None));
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
                            let _ = updates.unbounded_send(Update::CanRestore(false));
                        }
                        Request::Flush(done) => {
                            let _ = done.send(());
                            break;
                        }
                        #[cfg(test)]
                        Request::Barrier(done) => {
                            let _ = updates.unbounded_send(Update::Barrier(done));
                            continue;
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
                        // What the menu shows of an entry.
                        fn label(e: &Entry) -> (&str, &str, bool) {
                            let gone = e.availability == Availability::Gone;
                            (&e.original_path, &e.file_name, gone)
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
                                .any(|(a, b)| a.availability != b.availability);
                        history.entries = entries;
                        history.load_failed = load_failed;
                        if changed {
                            crate::shell::menus(cx);
                        }
                        if redraw {
                            cx.refresh_windows();
                        }
                    }
                    Update::Error(key, path) => super::show_error(key, path, cx),
                    Update::CanRestore(can) => super::offer_recent_restore(can, cx),
                    #[cfg(test)]
                    Update::Barrier(done) => {
                        let _ = done.send(());
                    }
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
    choose(path, false, cx);
}

pub fn open_recent_in_new_tab(path: PathBuf, cx: &App) {
    choose(path, true, cx);
}

/// Opens a recent file, or takes it off the list when it is gone. A network folder can stall
/// this check indefinitely, so neither the history writer nor the next file chosen waits for it.
fn choose(path: PathBuf, new_tab: bool, cx: &App) {
    let session = cx.global::<Session>();
    // A native menu can outlive a reorder or a clear.
    if session.profile.is_none()
        || !session
            .recent
            .entries
            .iter()
            .any(|e| Path::new(&e.original_path) == path)
    {
        return;
    }
    let (tx, rx) = oneshot::channel();
    let file = path.clone();
    // Without a thread the open itself reports what is wrong with the file.
    let _ = std::thread::Builder::new()
        .name("evb-recent-check".into())
        .spawn(move || {
            let _ = tx.send(is_missing(&file));
        });
    cx.spawn(async move |cx| {
        let missing = rx.await.unwrap_or(false);
        cx.update(|cx| {
            if missing {
                enqueue(Request::Missing(path), cx);
            } else if new_tab {
                crate::application::submit_in_new_tab(path, cx);
            } else {
                crate::application::submit(vec![path], cx);
            }
        });
    })
    .detach();
}

/// Ends the history writer: from here on it answers as little as one held up by a dead share.
#[cfg(test)]
pub(super) fn stop_writer_for_test(cx: &App) {
    let (done, _) = oneshot::channel();
    enqueue(Request::Flush(done), cx);
}

/// Waits until every previously queued history request has run and published to the UI state.
#[cfg(test)]
pub(super) fn drain_recent_for_test(cx: &mut gpui::TestAppContext) {
    let (tx, mut rx) = oneshot::channel();
    cx.update(|cx| enqueue(Request::Barrier(tx), cx));
    cx.run_until_parked();
    assert!(
        matches!(rx.try_recv(), Ok(Some(()))),
        "recent history worker did not settle"
    );
}

pub fn clear_recent(cx: &App) {
    enqueue(Request::Clear, cx);
}

pub fn remove_recent(path: PathBuf, cx: &App) {
    enqueue(Request::Remove(path), cx);
}

/// Whether the list holds a file that is certainly gone, not one that is only out of reach.
pub fn has_gone_recent(cx: &App) -> bool {
    recent_entries(cx)
        .iter()
        .any(|entry| entry.availability == Availability::Gone)
}

/// Takes the files that are gone off the list. Each is checked again first, on a thread of its own
/// as in `choose`, because a hint may be old and a network folder can stall.
pub fn remove_gone_recent(cx: &App) {
    let mut checked: HashMap<_, _> = recent_entries(cx)
        .iter()
        .filter(|entry| entry.availability == Availability::Gone)
        .map(|entry| (entry.original_path.clone(), Availability::Unreachable))
        .collect();
    if checked.is_empty() {
        return;
    }
    let (tx, mut answers) = mpsc::unbounded();
    for path in checked.keys().cloned() {
        let tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name("evb-recent-check".into())
            .spawn(move || {
                let found = look_up(Path::new(&path));
                let _ = tx.unbounded_send((path, found));
            });
    }
    drop(tx);
    let mut limit = cx.background_executor().timer(CHECK_LIMIT).fuse();
    cx.spawn(async move |cx| {
        loop {
            futures::select_biased! {
                answer = answers.next() => match answer {
                    Some((path, found)) => {
                        checked.insert(path, found);
                    }
                    None => break,
                },
                () = limit => break,
            }
        }
        cx.update(|cx| enqueue(Request::RemoveGone(checked), cx));
    })
    .detach();
}

/// Undoes the last `remove_gone_recent`, unless the list was cleared since.
pub fn restore_removed_recent(cx: &App) {
    enqueue(Request::RestoreRemoved, cx);
}

pub fn retry_recent(cx: &App) {
    enqueue(Request::Reload, cx);
}

pub fn recent_load_failed(cx: &App) -> bool {
    cx.try_global::<Session>()
        .is_some_and(|session| session.recent.load_failed)
}

/// `now` is the fact of the file at `path`.
pub fn reading_view(path: &Path, now: &str, cx: &App) -> Option<ReadingView> {
    Recent::view_at(&reading_views(cx)?, path, now)
}

/// The entries whose reading positions an open returns to, if the user wants that.
pub fn reading_views(cx: &App) -> Option<Arc<[Entry]>> {
    cx.global::<crate::shell::settings::Settings>()
        .active
        .remember_view
        .then(|| cx.global::<Session>().recent.entries.clone())
}

/// Remembers where the reader left `path`. `witness` names the version of it the view showed.
pub fn remember_view(path: &Path, witness: &str, view: ReadingView, cx: &App) {
    if cx
        .global::<crate::shell::settings::Settings>()
        .active
        .remember_view
    {
        enqueue(
            Request::Position(path.to_owned(), witness.to_owned(), view),
            cx,
        );
    }
}
