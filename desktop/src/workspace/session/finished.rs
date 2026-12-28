//! Only a selected result is checked. Listing never waits for PDF inspection.
use super::*;
use crate::{
    jobs::{Output, checkpoint::waiting},
    shell::settings::Settings,
};
use std::io;
const FAILURE: &str = "scanCleanup.openResultFailed";

#[derive(Default)]
pub(super) struct Results {
    entries: Vec<waiting::Entry>,
    busy: Option<PathBuf>,
    revision: u64,
}

pub(in crate::workspace) fn items(cx: &App) -> Vec<ui::ToastItem> {
    let Some(session) = cx.try_global::<Session>() else {
        return vec![];
    };
    let state = &session.finished;
    let text = |key| cx.global::<Settings>().active.strings.text(key).to_owned();
    let mut items = vec![];
    for (dir, entry) in &state.entries {
        let busy = state.busy.as_ref() == Some(dir);
        let key = match entry {
            _ if busy => "assistant.checking",
            Ok(r) if r["verify"] != true => "scanCleanup.completedTitle",
            _ => FAILURE,
        };
        let mut item = ui::ToastItem::new(
            format!("scan-{}", dir.display()),
            ui::ToastTone::Warning,
            text(key),
        )
        .lifetime(ui::ToastLifetime::Persistent)
        .dismissible(false);
        item.revision = Some(state.revision);
        match entry {
            Err(e) => item = item.details(e.to_string()),
            Ok(r) => {
                let name = r["name"].as_str().unwrap_or_default();
                let label = name.rsplit(['/', '\\']).next().unwrap_or_default();
                item = item.description(label.to_owned());
                if state.busy.is_none() {
                    for (discard, key) in [
                        (false, "scanCleanup.activity.step.open"),
                        (true, "externalDocuments.discardResult"),
                    ] {
                        let choice = (dir.clone(), r.clone(), discard);
                        item = item.action(ui::ToastAction::new(key, text(key), move |_, cx| {
                            run(Some(choice.clone()), cx)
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
    run(None, cx)
}

fn run(choice: Option<(PathBuf, Value, bool)>, cx: &mut App) {
    let Some(profile) = profile(cx) else { return };
    let existing = choice.as_ref().and_then(|(_, r, discard)| {
        if *discard || r["verify"] != true {
            return None;
        }
        documents(cx).find(|d| d.read(cx).directory().as_deref() == r["id"].as_str())
    });
    let session = cx.global_mut::<Session>();
    let Some(store) = session.store.clone() else {
        return;
    };
    let state = &mut session.finished;
    if state.busy.is_some() || session.quitting.is_some() {
        return;
    }
    state.busy = choice.as_ref().map(|c| c.0.clone());
    state.revision += 1;
    let revision = state.revision;
    cx.refresh_windows();
    let task = cx.background_executor().spawn(async move {
        let result = choice.map_or(Ok(None), |(dir, r, discard)| {
            waiting::act(&store, &dir, r.clone(), discard, |file| {
                let n = crate::engine::read_page_sizes(file)
                    .map_err(|e| io::Error::other(e.to_string()))?
                    .page_count;
                if r["kind"] != "scan-convert"
                    || n == 0
                    || r.get("summary").is_some_and(|s| s["outputPages"] != n)
                {
                    return Err(io::Error::other("invalid scan result"));
                }
                let name = r["name"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing name"))?;
                PilotEdit::generated_as(
                    &store,
                    name.into(),
                    file,
                    Some(r["id"].as_str().unwrap().into()),
                )
                .map_err(|e| io::Error::other(e.to_string()))
            })
        });
        (result, Output::recover(&profile, &store))
    });
    cx.spawn(async move |cx| {
        let (result, entries) = task.await;
        cx.update(|cx| {
            let session = cx.global_mut::<Session>();
            if session.finished.revision != revision {
                return;
            }
            session.finished.entries = entries;
            session.finished.busy = None;
            cx.refresh_windows();
            match result {
                Ok(made) if cx.global::<Session>().quitting.is_none() => {
                    let doc =
                        made.map(|e| document::recovered(e.source(), e, Default::default(), cx));
                    if let Some(doc) = doc.or(existing) {
                        let name = doc.read(cx).destination();
                        open_shared_in(doc, &name, None, cx);
                    }
                }
                Err(e) => {
                    show_error_with_reason(FAILURE, None, Some(e.to_string()), None, false, cx)
                }
                _ => {}
            }
        });
    })
    .detach();
}
