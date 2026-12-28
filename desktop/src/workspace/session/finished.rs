//! Defer overlapping orphans until after the first window. Only the result
//! owner may release them to ordinary document recovery.
use super::*;
use crate::jobs::{Output, checkpoint::waiting};
use crate::shell::settings::Settings;
use futures::future::Either::{Left as Live, Right as Open};
use std::io;
use waiting::Selected;
const FAILURE: &str = "scanCleanup.openResultFailed";
type Choice = (PathBuf, Value, bool);

#[derive(Default)]
pub(super) struct Results {
    entries: Vec<waiting::Entry>,
    busy: Option<PathBuf>,
    revision: u64,
}

pub(super) fn reserve(profile: &Path, store: &Store, waiting: &mut Waiting) -> Vec<Choice> {
    Output::list(profile, store, &mut waiting.adoptions)
        .into_iter()
        .filter_map(|(dir, r)| {
            let r = r.ok()?;
            let id = r["id"].as_str()?;
            waiting.adoptions.contains(id).then_some((dir, r, false))
        })
        .collect()
}

pub(in crate::workspace) fn items(cx: &App) -> Vec<ui::ToastItem> {
    let Some(session) = cx.try_global::<Session>() else {
        return vec![];
    };
    let state = &session.finished;
    let text = |key| cx.global::<Settings>().active.strings.text(key).to_owned();
    let mut items = vec![];
    for (dir, entry) in &state.entries {
        let key = match entry {
            _ if state.busy.as_ref() == Some(dir) => "assistant.checking",
            Ok(_) => "scanCleanup.completedTitle",
            _ => FAILURE,
        };
        let mut item = ui::ToastItem::new(
            format!("scan-{}", dir.display()),
            ui::ToastTone::Warning,
            text(key),
        )
        .lifetime(ui::ToastLifetime::Persistent)
        .dismissible(entry.is_err());
        item.revision = entry.is_ok().then_some(state.revision);
        match entry {
            Err(e) => {
                let retry =
                    ui::ToastAction::new("retry", text("common.retry"), |_, cx| refresh(cx));
                item = item
                    .details(format!("{}\n{e}", dir.display()))
                    .action(retry);
            }
            Ok(r) => {
                let name = r["name"].as_str().unwrap_or_default();
                let label = name.rsplit(['/', '\\']).next().unwrap_or_default();
                item = item.description(label.to_owned());
                if r.get("verify").is_some() {
                    item = item.details(text("scanCleanup.waitingCopyKept"));
                }
                if state.busy.is_none() {
                    for (discard, key) in [
                        (false, "scanCleanup.activity.step.open"),
                        (true, "externalDocuments.discardResult"),
                    ] {
                        let choice = (dir.clone(), r.clone(), discard);
                        item = item.action(ui::ToastAction::new(key, text(key), move |_, cx| {
                            run(vec![choice.clone()], cx)
                        }));
                    }
                }
            }
        }
        items.push(item);
    }
    items
}

pub(in crate::workspace) fn refresh(cx: &mut App) {
    run(vec![], cx)
}

fn open(store: &Store, r: &Value, selected: Selected) -> io::Result<Recovered> {
    let file = match selected {
        Selected::AlreadyAdopted(directory) => {
            let wanted = Reopen {
                directory,
                ..Reopen::default()
            };
            return recover_document(store, wanted, |p| Box::new(recovery::pages(p)))
                .0
                .map_err(|e| io::Error::other(format!("{e:?}")));
        }
        Selected::Pdf(file) => file,
    };
    let n = crate::engine::read_page_sizes(file)
        .map_err(|e| io::Error::other(e.to_string()))?
        .page_count;
    if r["kind"] != "scan-convert"
        || n == 0
        || r.get("summary").is_some_and(|s| s["outputPages"] != n)
    {
        return Err(io::Error::other("invalid scan result"));
    }
    let source = PathBuf::from(r["name"].as_str().unwrap_or_default());
    let id = r["id"].as_str().unwrap().to_owned();
    let edits = PilotEdit::generated_as(store, source.clone(), file, Some(id))
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(Recovered {
        source,
        edits,
        notes: Default::default(),
    })
}

pub(super) fn run(choices: Vec<Choice>, cx: &mut App) {
    let Some(profile) = profile(cx) else { return };
    let live: HashMap<_, _> = workspaces(cx)
        .into_iter()
        .filter(|_| !choices.is_empty())
        .filter_map(|h| h.read(cx).ok())
        .flat_map(|w| w.agent_tabs().1)
        .filter_map(|(tab, _, _, v)| Some((v.read(cx).owner()?.read(cx).directory()?, tab.clone())))
        .collect();
    let session = cx.global_mut::<Session>();
    let Some(store) = session.store.clone() else {
        return;
    };
    let state = &mut session.finished;
    if state.busy.is_some() || session.quitting.is_some() {
        return;
    }
    state.busy = choices.first().map(|c| c.0.clone());
    state.revision += 1;
    let revision = state.revision;
    cx.refresh_windows();
    let task = cx.background_executor().spawn(async move {
        let results: Vec<_> = choices
            .into_iter()
            .map(|(dir, r, discard)| {
                waiting::act(&store, &dir, r.clone(), discard, |selected| {
                    if let Selected::AlreadyAdopted(id) = &selected
                        && let Some(tab) = live.get(id)
                    {
                        return Ok(Live(tab.clone()));
                    }
                    open(&store, &r, selected).map(Open)
                })
            })
            .collect();
        (results, Output::recover(&profile, &store))
    });
    cx.spawn(async move |cx| {
        let (results, entries) = task.await;
        cx.update(|cx| {
            let session = cx.global_mut::<Session>();
            if session.finished.revision != revision {
                return;
            }
            session.finished.entries = entries;
            session.finished.busy = None;
            cx.refresh_windows();
            for result in results {
                match result {
                    Ok(Some(Live(tab))) => {
                        if let Some((handle, _)) = find_tab(&tab, cx) {
                            let _ = handle.update(cx, |w, window, cx| {
                                w.activate_tab(&tab, window, cx);
                                window.activate_window();
                            });
                        }
                    }
                    Ok(Some(Open(made))) if cx.global::<Session>().quitting.is_none() => {
                        let doc =
                            document::recovered(made.source.clone(), made.edits, made.notes, cx);
                        open_shared_in(doc, &made.source, None, cx);
                    }
                    Err(e) => {
                        show_error_with_reason(FAILURE, None, Some(e.to_string()), None, false, cx)
                    }
                    _ => {}
                }
            }
        });
    })
    .detach();
}
