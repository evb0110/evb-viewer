//! The history file has one writer. Preserve request order across opens, settled
//! reading positions and Clear History, and publish a read-only view to the UI.
use super::{App, Path, PathBuf, ReadingView, Recent, Session, oneshot};
use crate::jobs::files;
use crate::workspace::recent::{Availability, Entry, LIMIT, availability as look_up, version};
use futures::{FutureExt, StreamExt, channel::mpsc, stream::FuturesUnordered};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// A slow drive must not hold up later requests, including Clear and Flush.
const CHECK_LIMIT: Duration = Duration::from_secs(3);

async fn lookup<T: Send + 'static>(
    path: &Path,
    executor: &gpui::BackgroundExecutor,
    read: fn(&Path) -> Option<T>,
) -> Option<T> {
    let path = path.to_owned();
    futures::select_biased! {
        result = files::run(path.clone(), executor, move || read(&path)).fuse() => result,
        () = executor.timer(CHECK_LIMIT).fuse() => None,
    }
}

fn check_files<'a>(
    paths: impl Iterator<Item = &'a String>,
    executor: &gpui::BackgroundExecutor,
) -> FuturesUnordered<files::Answer<(String, Availability)>> {
    paths
        .cloned()
        .map(|path| {
            files::run(PathBuf::from(&path), executor, move || {
                let found = look_up(Path::new(&path));
                (path, found)
            })
        })
        .collect()
}

enum Request {
    Opened(PathBuf),
    LastSession(Vec<PathBuf>),
    /// Where the reader left the version of a file this store witness names.
    Position(PathBuf, String, ReadingView),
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecentLoad {
    Ready,
    Failed,
    Retrying,
}

impl From<bool> for RecentLoad {
    fn from(failed: bool) -> Self {
        if failed { Self::Failed } else { Self::Ready }
    }
}

pub(super) struct History {
    entries: Arc<[Entry]>,
    load: RecentLoad,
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
                    *pending = recent.entries().iter().take(LIMIT)
                        .map(|entry| entry.original_path.clone()).collect();
                    check_files(pending.iter(), &executor)
                };
                let mut pending = HashSet::new();
                let mut availability = scan(&recent, &mut pending);
                loop {
                    let job = futures::select_biased! {
                        job = jobs.next() => job,
                        answer = availability.select_next_some() => {
                            let (path, found) = answer;
                            if pending.remove(&path) && found != Availability::Present && recent.mark(&path, found) {
                                publish(&recent);
                            }
                            continue;
                        }
                    };
                    let Some(job) = job else { break };
                    match job {
                        Request::Opened(path) => {
                            let now = lookup(&path, &executor, version).await;
                            match recent.opened_at(&path, now) {
                                Ok(true) => {
                                    pending.remove(path.to_string_lossy().as_ref());
                                }
                                Ok(false) => continue,
                                Err(error) => {
                                    stderr_line!("Cannot update recent files: {error}");
                                    continue;
                                }
                            }
                        }
                        Request::Position(path, left, view) => {
                            let now = lookup(&path, &executor, |p| {
                                crate::store::witness::path_fact(p).ok().flatten()
                            })
                            .await;
                            match recent.remember_at(&path, &left, view, now) {
                                Ok(false) => continue,
                                Ok(true) => {}
                                Err(error) => {
                                    stderr_line!("Cannot save recent reading position: {error}")
                                }
                            }
                        }
                        Request::LastSession(paths) => {
                            if let Err(error) = recent.remember_session(&paths) {
                                stderr_line!("Cannot remember the last session: {error}");
                            }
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
                            availability.clear();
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
                            || history.load != load_failed.into()
                            || history.entries.iter().zip(entries.iter()).any(|(a, b)| {
                                a.availability != b.availability || a.stopped_at() != b.stopped_at()
                            });
                        history.entries = entries;
                        history.load = load_failed.into();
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
            load: load_failed.into(),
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

pub(in crate::workspace) fn remember_session(paths: Vec<PathBuf>, cx: &App) {
    enqueue(Request::LastSession(paths), cx);
}

/// Include older rows too. A drive that is temporarily away can be back by the click.
fn last_session(cx: &App) -> impl Iterator<Item = (usize, &str)> {
    cx.try_global::<Session>()
        .into_iter()
        .flat_map(|session| session.recent.entries.iter())
        .filter(|entry| entry.availability != Availability::Gone)
        .filter_map(|entry| Some((entry.last_session?, entry.original_path.as_str())))
}

pub fn last_session_count(cx: &App) -> usize {
    last_session(cx).count()
}

pub fn reopen_last_session(cx: &mut App) {
    let mut files: Vec<_> = last_session(cx).collect();
    files.sort_unstable_by_key(|&(order, _)| order);
    if !files.is_empty() {
        let paths = files
            .into_iter()
            .map(|(_, path)| PathBuf::from(path))
            .collect();
        crate::application::submit(paths, cx);
    }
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

pub fn open_recent(path: PathBuf, cx: &mut App) {
    choose(path, false, cx);
}

pub fn open_recent_in_new_tab(path: PathBuf, cx: &mut App) {
    choose(path, true, cx);
}

/// Submit the selected row directly to the application's cancellable file queue.
fn choose(path: PathBuf, new_tab: bool, cx: &mut App) {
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
    crate::application::submit_recent(path, new_tab, cx);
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
/// because a hint may be old and a network folder can stall.
pub fn remove_gone_recent(cx: &App) {
    let mut checked: HashMap<_, _> = recent_entries(cx)
        .iter()
        .filter(|entry| entry.availability == Availability::Gone)
        .map(|entry| (entry.original_path.clone(), Availability::Unreachable))
        .collect();
    if checked.is_empty() {
        return;
    }
    let mut answers = check_files(checked.keys(), cx.background_executor());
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

pub fn retry_recent(cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if session.profile.is_some() && session.recent.load != RecentLoad::Retrying {
        session.recent.load = RecentLoad::Retrying;
        enqueue(Request::Reload, cx);
        cx.refresh_windows();
    }
}

pub fn recent_load(cx: &App) -> RecentLoad {
    cx.try_global::<Session>()
        .map_or(RecentLoad::Ready, |session| session.recent.load)
}

/// `now` is the fact of the file at `path`.
pub fn reading_view(path: &Path, now: &str, cx: &App) -> Option<ReadingView> {
    Recent::view_at(&reading_views(cx)?, path, now)
}

/// The entries whose reading positions an open returns to, if the user wants that.
pub fn reading_views(cx: &App) -> Option<Arc<[Entry]>> {
    returns_to_place(cx).then(|| cx.global::<Session>().recent.entries.clone())
}

fn returns_to_place(cx: &App) -> bool {
    cx.global::<crate::shell::settings::Settings>()
        .active
        .remember_view
}

/// The page past the first one where opening `entry` starts, and how many there are.
pub fn opening_page(entry: &Entry, cx: &App) -> Option<(usize, usize)> {
    returns_to_place(cx).then(|| entry.stopped_at())?
}

/// Remembers where the reader left `path`, if the user wants that. `witness` names the version of it
/// the view showed.
pub fn remember_view(path: &Path, witness: &str, view: ReadingView, cx: &App) {
    if !returns_to_place(cx) {
        return;
    }
    enqueue(
        Request::Position(path.to_owned(), witness.to_owned(), view),
        cx,
    );
}

#[cfg(test)]
#[gpui::test]
fn a_silent_recent_folder_does_not_hide_a_missing_local_book(cx: &mut gpui::TestAppContext) {
    use std::{fs, time::Instant};
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone.pdf");
    let share = dir.path().join("share/book.pdf");
    fs::create_dir(share.parent().unwrap()).unwrap();
    let mut recent = Recent::load(Some(dir.path()), false).unwrap();
    for path in [&gone, &share] {
        fs::write(path, b"%PDF-1.4").unwrap();
        assert!(recent.opened(path).unwrap());
    }
    fs::remove_file(gone).unwrap();
    let mut lanes = files::testing::Guard::new(2, Duration::from_secs(60));
    lanes.hold(share);
    cx.update(|cx| {
        let options = super::tests::test_session(cx);
        super::install(
            Some(dir.path().to_owned()),
            None,
            recent,
            options,
            (900., 672.),
            cx,
        );
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        if cx.read(has_gone_recent) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "local book still shown as present"
        );
        std::thread::yield_now();
    }
    assert_eq!(lanes.waiting_count(), 1);
    cx.update(|cx| stop_writer_for_test(cx));
    cx.run_until_parked();
}
