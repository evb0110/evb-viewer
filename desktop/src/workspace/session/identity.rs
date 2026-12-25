//! A chosen file that only looks like the one an open document has, since a change could have left no trace.
//! A tab that has just read its file reads it anew (`Viewer::read_anew`). A document with work is compared
//! with the file here first, on a worker: the same bytes bring its tab to the front, others open beside it.
use super::*;
use crate::{application::grant::Standing, store::compare};

/// How often a wait for a running Save looks whether it has ended.
const SAVE_POLL: Duration = Duration::from_millis(50);

/// A comparison that takes longer than this says so.
const NOTICE: Duration = Duration::from_millis(400);

/// A drive that gives no answer for this long is not waited for: the file counts as another one.
const SILENT: Duration = Duration::from_secs(10);

/// How the questions to the open documents ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Settled {
    /// Every document that has the file knows it now.
    Known,
    /// A document wrote the file meanwhile. What was read of it is out of date: read it again.
    Rewritten,
    /// The reader does not wait any longer.
    Cancelled,
}

/// Runs `then` once every document that could have the file of `grant` has answered. `from_disk`: one with
/// unsaved edits is not wanted.
pub(super) fn settle(
    grant: Grant,
    from_disk: bool,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
    then: impl FnOnce(Settled, &mut App) + 'static,
) {
    // A Save can have written the file already, and the document not know it yet.
    let saves: Vec<_> = documents(cx)
        .filter(|document| {
            let document = document.read(cx);
            document.saving
                && match document.standing(&grant) {
                    Standing::Same => false,
                    Standing::Unproven => true,
                    Standing::Other => document.destination() == grant.path,
                }
        })
        .map(|document| document.downgrade())
        .collect();
    let asked: Vec<_> = documents(cx)
        .filter(|document| {
            document.read(cx).standing(&grant) == Standing::Unproven
                && !(from_disk && document.read(cx).dirty())
                && !tabs(cx).any(|tab| {
                    let tab = tab.read(cx);
                    tab.owner() == Some(document) && tab.is_unproved(&grant, cx)
                })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|document| {
            let edits = document.read(cx).edits.clone()?;
            let (closed, generation) =
                document.update(cx, |document, _| (document.compares(), document.generation));
            Some((document.downgrade(), generation, edits, closed))
        })
        .collect();
    if asked.is_empty() && saves.is_empty() {
        return then(Settled::Known, cx);
    }
    let watched: Vec<_> = asked
        .iter()
        .map(|(document, generation, ..)| (document.clone(), *generation))
        .collect();
    let stop = Stop::default();
    let shown = show_notice(&grant, target, stop.clone(), cx);
    let (file, stopped) = (grant.clone(), stop.clone());
    let (given_up, steps) = (Stop::default(), Arc::new(AtomicU64::new(0)));
    let (left, step) = (given_up.clone(), steps.clone());
    #[cfg(test)]
    let gate = cx.global::<Session>().readers.take_open_gate();
    let task = cx.background_executor().spawn(async move {
        #[cfg(test)]
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        let mut same = Vec::new();
        for (document, generation, edits, closed) in asked {
            let goes_on = || {
                step.fetch_add(1, Ordering::Relaxed);
                !stopped.stopped() && !closed.stopped() && !left.stopped()
            };
            let known = goes_on().then(|| edits.known_bytes()).flatten();
            let found = known
                .map(|known| compare::has_bytes(&file.path, file.version(), &known, goes_on))
                .transpose()
                .inspect_err(|error| log::warn!("Cannot compare an open document: {error}"));
            if matches!(found, Ok(Some(Some(true)))) {
                same.push((document, generation));
            }
        }
        same
    });
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let mut task = task.fuse();
        let same = loop {
            let before = steps.load(Ordering::Relaxed);
            futures::select_biased! {
                same = task => break same,
                _ = executor.timer(SILENT).fuse() => {
                    if steps.load(Ordering::Relaxed) == before {
                        given_up.stop();
                        break Vec::new();
                    }
                }
            }
        };
        let mut is_rewritten = !saves.is_empty();
        loop {
            let is_saving = cx.update(|cx| {
                is_rewritten |= watched.iter().any(|(document, generation)| {
                    document.upgrade().is_some_and(|document| {
                        let document = document.read(cx);
                        document.saving || document.generation != *generation
                    })
                });
                (saves.iter().chain(watched.iter().map(|watched| &watched.0)))
                    .any(|document| document.upgrade().is_some_and(|it| it.read(cx).saving))
            });
            if !is_saving || stop.stopped() {
                break;
            }
            executor.timer(SAVE_POLL).await;
        }
        cx.update(|cx| {
            drop(shown);
            if stop.stopped() {
                log(json!({"event": "open-cancelled"}), cx);
                return then(Settled::Cancelled, cx);
            }
            if is_rewritten {
                return then(Settled::Rewritten, cx);
            }
            for (document, generation) in same {
                let _ = document.update(cx, |document, _| {
                    if document.generation == generation && !document.saving {
                        document.adopt_proved(grant.clone());
                    }
                });
            }
            then(Settled::Known, cx);
        });
    })
    .detach();
}

/// A restored tab has read its file as `opened`. It joins the document other tabs of the file share,
/// or they join its own, as when the file is chosen again.
pub(crate) fn rejoin(
    tab: WeakEntity<crate::viewport::Viewer>,
    id: u64,
    opened: Opened,
    cx: &mut App,
) {
    // The tab is in the middle of an update.
    cx.defer(move |cx| {
        settle(
            opened.grant().clone(),
            true,
            None,
            cx,
            move |settled, cx| {
                let _ = tab.update(cx, |viewer, cx| match settled {
                    Settled::Known => viewer.join_read(id, opened.clone(), cx),
                    Settled::Rewritten => viewer.read_again(id, cx),
                    Settled::Cancelled => viewer.give_up_open(id, cx),
                });
                if settled == Settled::Known {
                    read_anew_elsewhere(&opened, cx);
                }
            },
        )
    });
}

/// The notice about the wait, with Cancel. It goes when the task returned is dropped.
fn show_notice(
    grant: &Grant,
    target: Option<crate::application::OpenTarget>,
    stop: Stop,
    cx: &mut App,
) -> Notice {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!("compare-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let path = grant.path.clone();
    let (ended, end) = oneshot::channel::<()>();
    let wait = cx.background_executor().timer(NOTICE);
    cx.spawn(async move |cx| {
        let mut end = end.fuse();
        futures::select_biased! {
            _ = end => return,
            _ = wait.fuse() => {}
        }
        let toasts = cx.update(|cx| {
            let toasts = target_window(target.as_ref(), cx)
                .0
                .and_then(|window| toasts_of(window, cx))?;
            let item = opening_notice(&id, &path, &stop, toasts.clone(), cx);
            toasts.update(cx, |host, cx| host.push(item, cx));
            Some(toasts)
        });
        let _ = end.await;
        if let Some(toasts) = toasts {
            cx.update(|cx| toasts.update(cx, |host, cx| host.remove(&id, cx)));
        }
    })
    .detach();
    Notice(ended)
}

struct Notice(#[allow(dead_code, reason = "held until the wait is over")] oneshot::Sender<()>);

fn tabs(cx: &App) -> impl Iterator<Item = Entity<crate::viewport::Viewer>> + use<> {
    workspaces(cx)
        .into_iter()
        .filter_map(|window| {
            let tabs = window.read(cx).ok()?.agent_tabs().1;
            Some(
                tabs.into_iter()
                    .map(|tab| tab.3.clone())
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect::<Vec<_>>()
        .into_iter()
}

/// The tabs still showing what they read before `opened` read the same file again show it too.
pub(crate) fn read_anew_elsewhere(opened: &Opened, cx: &mut App) {
    for tab in tabs(cx).collect::<Vec<_>>() {
        // A sleeping tab reads the file when it wakes.
        if !tab.read(cx).is_cold() && tab.read(cx).is_unproved(opened.grant(), cx) {
            tab.update(cx, |tab, cx| tab.read_anew(opened.clone(), cx));
        }
    }
}

/// The file at `path` was chosen again and cannot be read. A tab that has it open comes to the front and says
/// that its pages are those of before.
pub(crate) fn cannot_read_again(path: &Path, cx: &mut App) {
    for handle in workspaces(cx) {
        let is_told = handle
            .update(cx, |workspace, window, cx| {
                workspace.tell_unreadable(path, window, cx)
            })
            .unwrap_or(false);
        if is_told {
            return;
        }
    }
}
