//! The file the user is about to open. While the mouse rests on its Recent row, or from the moment the
//! button or Enter goes down, it is opened as the click will open it and held here, unseen. The click then
//! finds its reader in the registry, which matches the file and its revision, so a file that changed
//! meanwhile is read again. Letting go of the opened file is all it takes to stop its engine.
use super::{Workspace, open_granted, probe};
use crate::{
    jobs::HostTier,
    viewport::Opened,
    workspace::session::{self, reading_views},
};
use futures::channel::oneshot;
use gpui::{App, Task};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

/// How long the mouse rests on a row before its file is read.
pub(super) const REST: Duration = Duration::from_millis(80);
/// How long an opened file waits for the click.
pub(super) const KEPT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Ahead {
    file: Option<File>,
    /// The thread that opens a file. A slow disk can hold it up after its file was let go,
    /// and there is never a second one.
    worker: Weak<()>,
}

struct File {
    path: PathBuf,
    started: bool,
    /// The click came, so the mouse may leave the row.
    chosen: bool,
    _opened: Option<Opened>,
    /// Waits, opens and finally lets go of the file.
    _task: Task<()>,
}

impl Ahead {
    /// The queue opens `paths` now. Only a file it is about to take over stays.
    pub(super) fn opening(&mut self, paths: &[PathBuf]) {
        if self
            .file
            .as_ref()
            .is_some_and(|file| !paths.contains(&file.path))
        {
            self.file = None;
        }
    }

    /// The queue has opened `path` or failed to.
    pub(super) fn settled(&mut self, path: &Path) {
        if self.file.as_ref().is_some_and(|file| file.path == path) {
            self.file = None;
        }
    }

    pub(super) fn drop_file(&mut self) {
        self.file = None;
    }
}

/// The mouse came to the row of `path`.
pub(crate) fn pointed_at(path: &Path, cx: &mut App) {
    prepare(path, REST, cx);
}

/// The button or key that opens `path` went down.
pub(crate) fn pressed(path: &Path, cx: &mut App) {
    let file = &cx.global::<Workspace>().ahead.file;
    if file
        .as_ref()
        .is_none_or(|file| file.path != path || !file.started)
    {
        prepare(path, Duration::ZERO, cx);
    }
}

/// The mouse left the row of `path`.
pub(crate) fn left(path: &Path, cx: &mut App) {
    let ahead = &mut cx.global_mut::<Workspace>().ahead;
    if ahead
        .file
        .as_ref()
        .is_some_and(|file| file.path == path && !file.chosen)
    {
        ahead.file = None;
    }
}

/// `path` was clicked and reaches the open queue next.
pub(crate) fn chosen(path: &Path, cx: &mut App) {
    if let Some(file) = &mut cx.global_mut::<Workspace>().ahead.file
        && file.path == path
    {
        file.chosen = true;
    }
}

/// Drops any speculative hover/press pre-opened document to free its engine immediately.
pub(crate) fn clear(cx: &mut App) {
    if cx.has_global::<Workspace>() {
        cx.global_mut::<Workspace>().ahead.drop_file();
    }
}

fn prepare(path: &Path, wait: Duration, cx: &mut App) {
    // A machine this small has neither cores nor memory for guesses.
    if !cfg!(test)
        && (crate::jobs::host_tier() == HostTier::Low
            || !crate::viewport::speculative_admission_allowed(cx))
    {
        return;
    }
    let path = path.to_owned();
    let task = cx.spawn({
        let path = path.clone();
        async move |cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            // Dropping `File` ends this task, so from here on it is still the one shown.
            if let Some(opening) = cx.update(|cx| start(path, cx))
                && let Ok(opened) = opening.await
            {
                cx.update(|cx| {
                    if let Some(file) = &mut cx.global_mut::<Workspace>().ahead.file {
                        file._opened = Some(opened);
                    }
                });
                cx.background_executor().timer(KEPT).await;
            }
            // Ends this task as well, so it comes last.
            cx.update(|cx| cx.global_mut::<Workspace>().ahead.drop_file());
        }
    });
    cx.global_mut::<Workspace>().ahead.file = Some(File {
        path,
        started: false,
        chosen: false,
        _opened: None,
        _task: task,
    });
}

/// Skips files stored only online so hovering or pressing on a Recent row never triggers
/// an unasked cloud download. Clicking still opens them through the main open queue.
fn open_ahead(
    path: PathBuf,
    readers: crate::viewport::Readers,
    recent: Option<Arc<[crate::workspace::recent::Entry]>>,
) -> Option<Opened> {
    if super::online::is_online_only(&path) {
        return None;
    }
    probe(path)
        .and_then(|grant| open_granted(grant, readers, recent))
        .ok()
}

/// Opens `path` on a thread of its own, unless the machine has other work for the user.
fn start(path: PathBuf, cx: &mut App) -> Option<oneshot::Receiver<Opened>> {
    let working = session::documents(cx).any(|document| document.read(cx).runs_a_job());
    let recent = reading_views(cx);
    let readers = cx.global::<session::Session>().readers.clone();
    let workspace = cx.global_mut::<Workspace>();
    if working || !workspace.queue.items.is_empty() || workspace.ahead.worker.strong_count() > 0 {
        return None;
    }
    let (sender, opened) = oneshot::channel();
    let busy = Arc::new(());
    workspace.ahead.worker = Arc::downgrade(&busy);
    workspace.ahead.file.as_mut()?.started = true;
    std::thread::Builder::new()
        .name("evb-open-ahead".into())
        .spawn(move || {
            // A protected, damaged or missing file is for the click to report.
            if let Some(file) = open_ahead(path, readers, recent) {
                let _ = sender.send(file);
            }
            drop(busy);
        })
        .ok()?;
    Some(opened)
}

/// The foreground task has received the reader and another row can start its worker.
#[cfg(test)]
pub(crate) fn held_for_test(path: &Path, cx: &App) -> bool {
    let ahead = &cx.global::<Workspace>().ahead;
    ahead.worker.strong_count() == 0
        && ahead
            .file
            .as_ref()
            .is_some_and(|file| file.path == path && file._opened.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::Readers;

    #[test]
    fn open_ahead_skips_online_only_files_and_opens_local_ones() {
        let dir = crate::store::testing::scratch("ahead-online-only");
        let path = dir.join("recent.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let readers = Readers::default();
        let _seeded = readers.inert_pdf_pages(path.clone(), vec![]);

        {
            let _online = super::super::online::FakeOnline::mark(&path);
            assert!(
                open_ahead(path.clone(), readers.clone(), None).is_none(),
                "read-ahead must not open a file stored only online"
            );
        }

        assert!(
            open_ahead(path.clone(), readers, None).is_some(),
            "local file still opens ahead"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
