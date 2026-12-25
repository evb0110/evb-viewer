//! A chosen file that only looks like the one an open document has, since a change could have left no trace.
//! A tab that has just read its file reads it anew (`Viewer::read_anew`). A document with work is compared
//! with the file here first, on a worker: the same bytes bring its tab to the front, others open beside it.
use super::*;
use crate::{application::grant::Standing, store::compare};

/// A comparison that takes longer than this says so.
const NOTICE: Duration = Duration::from_millis(400);

/// Runs `then` once every document that could have the file of `grant` has answered. Cancel ends the open.
pub(super) fn settle(
    grant: Grant,
    target: Option<crate::application::OpenTarget>,
    cx: &mut App,
    then: impl FnOnce(&mut App) + 'static,
) {
    let asked: Vec<_> = documents(cx)
        .filter(|document| {
            document.read(cx).standing(&grant) == Standing::Unproven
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
    if asked.is_empty() {
        return then(cx);
    }
    let stop = Stop::default();
    let shown = show_notice(&grant, target, stop.clone(), cx);
    let (file, stopped) = (grant.clone(), stop.clone());
    #[cfg(test)]
    let gate = cx.global::<Session>().readers.take_open_gate();
    let task = cx.background_executor().spawn(async move {
        #[cfg(test)]
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        let mut same = Vec::new();
        for (document, generation, edits, closed) in asked {
            if has_known_bytes(&file, &edits, || !stopped.stopped() && !closed.stopped()) {
                same.push((document, generation));
            }
        }
        same
    });
    cx.spawn(async move |cx| {
        let same = task.await;
        cx.update(|cx| {
            drop(shown);
            if stop.stopped() {
                return log(json!({"event": "open-cancelled"}), cx);
            }
            for (document, generation) in same {
                let _ = document.update(cx, |document, _| {
                    // A Save meanwhile wrote other bytes.
                    if document.generation == generation {
                        document.adopt_proved(grant.clone());
                    }
                });
            }
            then(cx);
        });
    })
    .detach();
}

/// Whether the file of `grant` has the bytes that `edits` opened or last saved.
fn has_known_bytes(
    grant: &Grant,
    edits: &crate::pilot_edit::PilotEdit,
    goes_on: impl Fn() -> bool,
) -> bool {
    let known = goes_on().then(|| edits.known_bytes()).flatten();
    let found = known
        .map(|known| compare::has_bytes(&grant.path, grant.version(), &known, goes_on))
        .transpose()
        .inspect_err(|error| log::warn!("Cannot compare an open document: {error}"));
    matches!(found, Ok(Some(Some(true))))
}

/// Runs `then` once `document` has been compared with the file of `grant` that a waking
/// tab of it has read. The same bytes prove the file.
pub(crate) fn prove(
    document: &Entity<SharedDocument>,
    grant: Grant,
    cx: &mut App,
    then: impl FnOnce(&mut App) + 'static,
) {
    let Some(edits) = document.read(cx).edits.clone() else {
        return then(cx);
    };
    let (closed, generation) =
        document.update(cx, |document, _| (document.compares(), document.generation));
    let document = document.downgrade();
    let file = grant.clone();
    let task = cx
        .background_executor()
        .spawn(async move { has_known_bytes(&file, &edits, || !closed.stopped()) });
    cx.spawn(async move |cx| {
        let is_same = task.await;
        cx.update(|cx| {
            let _ = document.update(cx, |document, _| {
                if is_same && document.generation == generation {
                    document.adopt_proved(grant);
                }
            });
            then(cx);
        });
    })
    .detach();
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
pub(super) fn read_anew_elsewhere(opened: &Opened, cx: &mut App) {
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
