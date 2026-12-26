//! The one owner of reading memory: recent opens, settled reading positions,
//! last-session open tabs, and Clear History share one serialized writer and
//! publish a read-only view to the UI.
use super::{App, Path, PathBuf, ReadingView, Recent, Session, oneshot};
use crate::workspace::{
    last_session::{LastSession, LastWindow},
    recent::{Availability, Entry, LIMIT, availability as look_up, is_missing},
};
use futures::{FutureExt, StreamExt, channel::mpsc, future::Fuse};
use std::{
    collections::{HashMap, HashSet},
    io,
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
    SaveLastSession(Option<LastSession>),
    PruneLastSessionPaths(HashSet<PathBuf>),
    BeginReopen,
    Quit(Vec<LastWindow>),
    ClearLastSession,
    Clear,
    #[cfg(test)]
    Sync(oneshot::Sender<()>),
    Flush(oneshot::Sender<()>),
}

enum Update {
    Entries {
        entries: Arc<[Entry]>,
        load_failed: bool,
    },
    LastSession {
        session: Option<LastSession>,
        /// True only for the initial async startup load so explicit UI changes win.
        initial: bool,
    },
    Error(&'static str, Option<PathBuf>),
    /// Whether gone files were just removed and Undo can bring them back.
    CanRestore(bool),
}

pub(super) struct History {
    entries: Arc<[Entry]>,
    load_failed: bool,
    last_session: Option<Arc<LastSession>>,
    last_session_mutated: bool,
    reopening_last_session: bool,
    requests: mpsc::UnboundedSender<Request>,
}

impl History {
    pub(super) fn start(
        profile: Option<PathBuf>,
        mut recent: Recent,
        load_last_session: bool,
        cx: &mut App,
    ) -> Self {
        let entries = Arc::from(recent.entries());
        let load_failed = recent.load_failed();
        let (requests, mut jobs) = mpsc::unbounded();
        let (updates, mut results) = mpsc::unbounded();
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                let mut last_session_disk_checked = load_last_session || profile.is_none();
                let mut last_session_disk = if load_last_session {
                    profile
                        .as_deref()
                        .and_then(|dir| LastSession::load(Some(dir)))
                } else {
                    None
                };
                if let Some(loaded) = last_session_disk.clone() {
                    let _ = updates.unbounded_send(Update::LastSession {
                        session: Some(loaded),
                        initial: true,
                    });
                }
                let prune_last_session =
                    |disk: &mut Option<LastSession>,
                     checked: &mut bool,
                     removed: &HashSet<PathBuf>|
                     -> io::Result<Option<Option<LastSession>>> {
                        if !*checked {
                            *checked = true;
                            *disk = profile
                                .as_deref()
                                .and_then(|dir| LastSession::load(Some(dir)));
                        }
                        let Some(current) = disk.as_ref() else {
                            return Ok(None);
                        };
                        let next = current.without_paths(removed);
                        if next.as_ref() == Some(current) {
                            return Ok(None);
                        }
                        if let Some(dir) = profile.as_deref() {
                            LastSession::save(dir, next.as_ref())?;
                        }
                        *disk = next.clone();
                        Ok(Some(next))
                    };
                let publish = |r: &Recent| {
                    let _ = updates.unbounded_send(Update::Entries {
                        entries: Arc::from(r.entries()),
                        load_failed: r.load_failed(),
                    });
                };
                // A network folder can stall a stat indefinitely. Keep the history writer
                // available, and drop the scan's result on Clear or a successful reload.
                let scan = |recent: &Recent, pending: &mut HashSet<String>| {
                    let entries: Vec<Entry> =
                        recent.entries().iter().take(LIMIT).cloned().collect();
                    *pending = entries
                        .iter()
                        .map(|entry| entry.original_path.clone())
                        .collect();
                    executor
                        .spawn(async move {
                            entries
                                .into_iter()
                                .filter_map(|entry| {
                                    let path = Path::new(&entry.original_path);
                                    let found = look_up(path);
                                    let verified = found == Availability::Present
                                        && entry.matches_disk_reading_view();
                                    (found != Availability::Present || verified).then_some((
                                        entry.original_path,
                                        found,
                                        verified,
                                    ))
                                })
                                .collect::<Vec<_>>()
                        })
                        .fuse()
                };
                let mut preserve_unopened = false;
                let mut forgotten = HashSet::new();
                let mut pending = HashSet::new();
                let mut availability = scan(&recent, &mut pending);
                loop {
                    let job = futures::select_biased! {
                        job = jobs.next() => job,
                        probed = availability => {
                            let mut changed = false;
                            for (path, found, verified) in probed {
                                changed |= pending.remove(&path)
                                    && recent.mark_probe(&path, found, verified);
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
                        Request::Opened(path) => {
                            forgotten.remove(&path);
                            match recent.opened(&path) {
                                Ok(true) => {
                                    // This open is newer evidence than the in-flight scan.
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
                            match recent.remember(&path, &left, view) {
                                Ok(false) => continue,
                                Ok(true) => {}
                                Err(error) => {
                                    stderr_line!("Cannot save recent reading position: {error}")
                                }
                            }
                        }
                        Request::Missing(path) => {
                            let removed: HashSet<PathBuf> = [path.clone()].into_iter().collect();
                            if let Ok(Some(next)) = prune_last_session(
                                &mut last_session_disk,
                                &mut last_session_disk_checked,
                                &removed,
                            ) {
                                let _ = updates.unbounded_send(Update::LastSession {
                                    session: next,
                                    initial: false,
                                });
                            }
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
                            forgotten.insert(path.clone());
                            let recent_err = recent.remove(&path).err();
                            if let Some(error) = &recent_err {
                                stderr_line!(
                                    "Cannot remove recent file {}: {error}",
                                    path.display()
                                );
                            }
                            let removed: HashSet<PathBuf> = [path.clone()].into_iter().collect();
                            let last_err = match prune_last_session(
                                &mut last_session_disk,
                                &mut last_session_disk_checked,
                                &removed,
                            ) {
                                Ok(Some(next)) => {
                                    let _ = updates.unbounded_send(Update::LastSession {
                                        session: next,
                                        initial: false,
                                    });
                                    None
                                }
                                Ok(None) => None,
                                Err(error) => {
                                    stderr_line!(
                                        "Cannot remove {} from last session: {error}",
                                        path.display()
                                    );
                                    Some(error)
                                }
                            };
                            if recent_err.is_some() || last_err.is_some() {
                                let _ = updates.unbounded_send(Update::Error(
                                    "errors.recent.remove",
                                    Some(path),
                                ));
                                if recent_err.is_some() {
                                    continue;
                                }
                            }
                        }
                        Request::RemoveGone(checked) => match recent.remove_gone(&checked) {
                            Ok(true) => {
                                let removed: HashSet<PathBuf> =
                                    recent.removed_paths().into_iter().collect();
                                forgotten.extend(removed.iter().cloned());
                                match prune_last_session(
                                    &mut last_session_disk,
                                    &mut last_session_disk_checked,
                                    &removed,
                                ) {
                                    Ok(Some(next)) => {
                                        let _ = updates.unbounded_send(Update::LastSession {
                                            session: next,
                                            initial: false,
                                        });
                                    }
                                    Ok(None) => {}
                                    Err(error) => {
                                        stderr_line!(
                                            "Cannot prune gone files from last session: {error}"
                                        );
                                        let _ = updates.unbounded_send(Update::Error(
                                            "errors.recent.remove",
                                            None,
                                        ));
                                    }
                                }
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
                        Request::SaveLastSession(next) => {
                            if let Some(dir) = profile.as_deref() {
                                match LastSession::save(dir, next.as_ref()) {
                                    Ok(()) => {
                                        last_session_disk = next;
                                        last_session_disk_checked = true;
                                    }
                                    Err(error) => {
                                        stderr_line!("Cannot save last session: {error}");
                                    }
                                }
                            } else {
                                last_session_disk = next;
                                last_session_disk_checked = true;
                            }
                            continue;
                        }
                        Request::PruneLastSessionPaths(removed) => {
                            if let Err(error) = prune_last_session(
                                &mut last_session_disk,
                                &mut last_session_disk_checked,
                                &removed,
                            ) {
                                stderr_line!("Cannot update last session: {error}");
                            }
                            continue;
                        }
                        Request::BeginReopen => {
                            preserve_unopened = true;
                            continue;
                        }
                        Request::Quit(mut windows) => {
                            // The writer has already applied all forget/clear and successful open
                            // requests, even when their UI updates have not yet arrived.
                            if preserve_unopened && let Some(previous) = &last_session_disk {
                                let captured = windows
                                    .iter()
                                    .flat_map(|window| &window.tabs)
                                    .map(|tab| tab.path.clone())
                                    .collect();
                                windows.extend(previous.without_missing(&captured));
                            }
                            let next = LastSession::from_windows(windows)
                                .and_then(|session| session.without_paths(&forgotten));
                            if let Some(dir) = profile.as_deref()
                                && let Err(error) = LastSession::save(dir, next.as_ref())
                            {
                                stderr_line!("Cannot save last session: {error}");
                            }
                            continue;
                        }
                        Request::ClearLastSession => {
                            if let Some(dir) = profile.as_deref() {
                                if let Err(error) = LastSession::clear(dir) {
                                    stderr_line!("Cannot clear last session: {error}");
                                    let _ = updates
                                        .unbounded_send(Update::Error("errors.recent.clear", None));
                                } else {
                                    last_session_disk = None;
                                    last_session_disk_checked = true;
                                }
                            } else {
                                last_session_disk = None;
                                last_session_disk_checked = true;
                            }
                            continue;
                        }
                        Request::Clear => {
                            preserve_unopened = false;
                            forgotten.extend(
                                recent
                                    .entries()
                                    .iter()
                                    .map(|entry| PathBuf::from(&entry.original_path)),
                            );
                            if let Some(previous) = &last_session_disk {
                                forgotten.extend(previous.document_paths());
                            }
                            let last_error = profile
                                .as_deref()
                                .and_then(|dir| LastSession::clear(dir).err());
                            if let Some(error) = &last_error {
                                stderr_line!("Cannot clear last session: {error}");
                            } else {
                                last_session_disk = None;
                                last_session_disk_checked = true;
                                let _ = updates.unbounded_send(Update::LastSession {
                                    session: None,
                                    initial: false,
                                });
                            }
                            let recent_error = recent.clear().err();
                            if recent_error.is_none() {
                                availability = Fuse::terminated();
                                pending.clear();
                                let _ = updates.unbounded_send(Update::CanRestore(false));
                                publish(&recent);
                            }
                            if last_error.is_some() || recent_error.is_some() {
                                let _ = updates
                                    .unbounded_send(Update::Error("errors.recent.clear", None));
                            }
                            continue;
                        }
                        #[cfg(test)]
                        Request::Sync(done) => {
                            let _ = done.send(());
                            continue;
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
                            || history.entries.iter().zip(entries.iter()).any(|(a, b)| {
                                a.availability != b.availability
                                    || a.reading_progress() != b.reading_progress()
                            });
                        history.entries = entries;
                        history.load_failed = load_failed;
                        if changed {
                            crate::shell::menus(cx);
                        }
                        if redraw {
                            cx.refresh_windows();
                        }
                    }
                    Update::LastSession { session, initial } => {
                        let remember_view = cx
                            .try_global::<crate::shell::settings::Settings>()
                            .is_some_and(|settings| settings.active.remember_view);
                        let history = &mut cx.global_mut::<Session>().recent;
                        if initial && (history.last_session_mutated || !remember_view) {
                            return;
                        }
                        let next = session.filter(|_| remember_view).map(Arc::new);
                        if history.last_session != next {
                            history.last_session = next;
                            cx.refresh_windows();
                        }
                    }
                    Update::Error(key, path) => super::show_error(key, path, cx),
                    Update::CanRestore(can) => super::offer_recent_restore(can, cx),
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
            last_session: None,
            last_session_mutated: false,
            reopening_last_session: false,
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

pub fn clear_recent(cx: &mut App) {
    let profile_absent = cx.global::<Session>().profile.is_none();
    let changed = {
        let history = &mut cx.global_mut::<Session>().recent;
        let was_reopening = std::mem::replace(&mut history.reopening_last_session, false);
        if profile_absent {
            history.last_session_mutated = true;
            history.last_session.take().is_some() || was_reopening
        } else {
            was_reopening
        }
    };
    if changed {
        cx.refresh_windows();
    }
    enqueue(Request::Clear, cx);
}

/// Immediately erases `last-session.json` and clears any Start offer when the user turns off
/// `rememberDocumentView`.
pub(crate) fn on_remember_view_disabled(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let changed = {
        let history = &mut cx.global_mut::<Session>().recent;
        history.last_session_mutated = true;
        let had_last = history.last_session.take().is_some();
        let was_reopening = std::mem::replace(&mut history.reopening_last_session, false);
        had_last || was_reopening
    };
    enqueue(Request::ClearLastSession, cx);
    if changed {
        cx.refresh_windows();
    }
}

pub fn last_session(cx: &App) -> Option<Arc<LastSession>> {
    if !cx
        .try_global::<crate::shell::settings::Settings>()
        .is_some_and(|settings| settings.active.remember_view)
    {
        return None;
    }
    cx.try_global::<Session>()?.recent.last_session.clone()
}

pub fn has_last_session(cx: &App) -> bool {
    last_session(cx).is_some()
}

pub fn reopening_last_session(cx: &App) -> bool {
    cx.try_global::<Session>()
        .is_some_and(|session| session.recent.reopening_last_session)
}

pub(crate) fn save_last_session(next: Option<LastSession>, cx: &mut App) {
    if !cx.has_global::<Session>() || cx.global::<Session>().profile.is_none() {
        return;
    }
    {
        let history = &mut cx.global_mut::<Session>().recent;
        history.last_session_mutated = true;
        history.last_session = next.clone().map(Arc::new);
        history.reopening_last_session = false;
    }
    enqueue(Request::SaveLastSession(next), cx);
}

pub(crate) fn dismiss_last_session(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let had_profile = cx.global::<Session>().profile.is_some();
    let changed = {
        let history = &mut cx.global_mut::<Session>().recent;
        let was_mutated = history.last_session_mutated;
        history.last_session_mutated = true;
        let had_last = history.last_session.take().is_some();
        let was_reopening = std::mem::replace(&mut history.reopening_last_session, false);
        had_last || was_reopening || (!was_mutated && had_profile)
    };
    if changed {
        enqueue(Request::SaveLastSession(None), cx);
        cx.refresh_windows();
    }
}

pub(crate) fn begin_reopen_last_session(cx: &mut App) -> Option<Arc<LastSession>> {
    if !cx
        .try_global::<crate::shell::settings::Settings>()
        .is_some_and(|settings| settings.active.remember_view)
    {
        return None;
    }
    let last = {
        let history = &mut cx.global_mut::<Session>().recent;
        if history.reopening_last_session {
            return None;
        }
        let last = history.last_session.clone()?;
        history.reopening_last_session = true;
        last
    };
    enqueue(Request::BeginReopen, cx);
    cx.refresh_windows();
    Some(last)
}

/// Finishes the asynchronous availability probe phase of Reopen without discarding unresolved or
/// not-yet-opened files from `last-session.json`. Returns `false` if the offer was cancelled or
/// dismissed while probing.
pub(crate) fn finish_reopen_last_session_probe(cx: &mut App) -> bool {
    if !cx.has_global::<Session>() {
        return false;
    }
    let active = std::mem::replace(
        &mut cx.global_mut::<Session>().recent.reopening_last_session,
        false,
    );
    if active {
        cx.refresh_windows();
    }
    active
}

/// Removes `paths` from the active last-session offer and `last-session.json`, leaving any other
/// files (such as files on unmounted/hung drives or files that failed to open) intact.
fn prune_last_session_paths(paths: &HashSet<PathBuf>, cx: &mut App) {
    if paths.is_empty() || !cx.has_global::<Session>() {
        return;
    }
    let changed = {
        let history = &mut cx.global_mut::<Session>().recent;
        history.last_session_mutated = true;
        let Some(current) = history.last_session.as_deref() else {
            return;
        };
        let next = current.without_paths(paths);
        if next.as_ref() == Some(current) {
            false
        } else {
            history.last_session = next.map(Arc::new);
            true
        }
    };
    if changed {
        enqueue(Request::PruneLastSessionPaths(paths.clone()), cx);
        cx.refresh_windows();
    }
}

/// Retires `path` from `last-session.json` once its reopened tab has actually opened.
pub(crate) fn last_session_path_opened(path: &Path, cx: &mut App) {
    let paths: HashSet<PathBuf> = [path.to_path_buf()].into_iter().collect();
    prune_last_session_paths(&paths, cx);
}

pub(crate) fn save_quit_windows(windows: Vec<LastWindow>, cx: &mut App) {
    if cx.global::<Session>().profile.is_none() {
        return;
    }
    if cx
        .global::<crate::shell::settings::Settings>()
        .active
        .remember_view
    {
        enqueue(Request::Quit(windows), cx);
    } else {
        save_last_session(None, cx);
    }
}

pub(crate) fn cancel_reopen_last_session(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    if std::mem::replace(
        &mut cx.global_mut::<Session>().recent.reopening_last_session,
        false,
    ) {
        cx.refresh_windows();
    }
}

#[cfg(test)]
pub(crate) fn sync_history_for_test(cx: &App) -> oneshot::Receiver<()> {
    let (done, rx) = oneshot::channel();
    if cx.global::<Session>().profile.is_some() {
        enqueue(Request::Sync(done), cx);
    } else {
        let _ = done.send(());
    }
    rx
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

/// Pure in-memory lookup of the remembered reading view matching an already-captured file fact.
/// Performs no disk I/O so it is safe on the UI thread.
pub fn reading_view_for(path: &Path, opened_fact: &str, cx: &App) -> Option<ReadingView> {
    Recent::view_for(&reading_views(cx)?, path, opened_fact)
}

#[cfg(test)]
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
