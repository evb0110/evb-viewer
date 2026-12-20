//! The MCP servers' request threads reach the windows only through this
//! bridge: each job runs on the UI thread, which checks a command's guard
//! against the live tab in the same step that applies it. Page text is read
//! off the UI thread from the revision the view shows, by a short-lived
//! engine reader.
use super::{
    http::Cancel,
    workspace::{Command, Guard, Kind, Outcome, PaneView, TabView, Workspace, WorkspaceView},
};
use crate::workspace::{session, window::WorkspaceWindow};
use futures::channel::mpsc::UnboundedSender;
use gpui::{App, WindowHandle};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

const JOB_TIMEOUT: Duration = Duration::from_secs(30);
const SAVE_TIMEOUT: Duration = Duration::from_secs(120);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub type Job = Box<dyn FnOnce(&mut App) + Send>;
/// Each tab's id and the bytes its view reads at which engine revision.
type Reads = Vec<(String, Option<(PathBuf, String)>)>;

pub struct Bridge {
    jobs: UnboundedSender<Job>,
}

impl Bridge {
    pub fn new(jobs: UnboundedSender<Job>) -> Self {
        Self { jobs }
    }

    fn call<T: Send + 'static>(
        &self,
        cancel: &Cancel,
        job: impl FnOnce(&mut App) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (send, receive) = mpsc::channel();
        self.jobs
            .unbounded_send(Box::new(move |cx| {
                let _ = send.send(job(cx));
            }))
            .map_err(|_| "EVB Viewer is closing.".to_owned())?;
        let deadline = Instant::now() + JOB_TIMEOUT;
        loop {
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("EVB Viewer is closing.".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.is_cancelled() {
                        return Err("MCP HTTP request was aborted.".into());
                    }
                    if Instant::now() > deadline {
                        return Err("EVB Viewer did not answer in time.".into());
                    }
                }
            }
        }
    }
}

/// The window an external caller means: the given one, else the front one.
fn target(window: Option<u64>, cx: &App) -> Result<WindowHandle<WorkspaceWindow>, String> {
    let windows = session::workspaces(cx);
    match window {
        Some(id) => windows
            .into_iter()
            .find(|w| w.window_id().as_u64() == id)
            .ok_or_else(|| format!("Window {id} is not open.")),
        None => session::front(cx)
            .or_else(|| windows.into_iter().next())
            .ok_or_else(|| "No EVB Viewer window is open.".into()),
    }
}

/// Typed state of one window, with the engine revision each tab reads.
pub fn view_of(
    handle: WindowHandle<WorkspaceWindow>,
    cx: &App,
) -> Result<(WorkspaceView, Reads), String> {
    let workspace = handle
        .read(cx)
        .map_err(|_| "The window has closed.".to_owned())?;
    let (active, tabs) = workspace.agent_tabs();
    let mut view = WorkspaceView {
        window: handle.window_id().as_u64(),
        active_tab: active.cloned(),
        recent: session::recent_files(cx),
        ..WorkspaceView::default()
    };
    let mut reads = Vec::new();
    for (tab, pane, shown, viewer) in tabs {
        let state = viewer.read(cx).agent_tab(cx);
        let kind = match (&state.path, state.djvu) {
            (None, _) => Kind::Empty,
            (Some(_), true) => Kind::Djvu,
            (Some(_), false) => Kind::Pdf,
        };
        match view.panes.iter_mut().find(|p| &p.pane_id == pane) {
            Some(existing) => existing.tab_ids.push(tab.clone()),
            None => view.panes.push(PaneView {
                pane_id: pane.clone(),
                tab_ids: vec![tab.clone()],
                active_tab: None,
            }),
        }
        if shown && let Some(p) = view.panes.iter_mut().find(|p| &p.pane_id == pane) {
            p.active_tab = Some(tab.clone());
        }
        if active == Some(tab) {
            view.active_pane = Some(pane.clone());
        }
        reads.push((tab.clone(), state.read.clone()));
        view.tabs.push(TabView {
            tab_id: tab.clone(),
            pane_id: Some(pane.clone()),
            file_name: state.file_name,
            path: state.path,
            kind,
            dirty: state.dirty,
            saving: state.saving,
            opening: state.opening,
            open_error: state.failed,
            current_page: state.current_page,
            total_pages: state.page_count,
            page_labels: state.page_labels,
            instance: state.instance,
            revision: state.revision,
        });
    }
    Ok((view, reads))
}

fn run(
    window: Option<u64>,
    command: Command,
    guard: Option<Guard>,
    cx: &mut App,
) -> Result<(Outcome, Option<(u64, String)>), String> {
    let handle = target(window, cx)?;
    let (view, _) = view_of(handle, cx)?;
    let id = match &command {
        Command::ActivateTab { tab_id } => Some(tab_id.clone()),
        Command::GoToPage { tab_id, .. } | Command::Save { tab_id } => tab_id.clone(),
    }
    .or_else(|| view.active_tab.clone())
    .ok_or("No active tab is available.")?;
    let tab = view
        .tab(&id)
        .cloned()
        .ok_or_else(|| format!("Tab {id} is not open."))?;
    // Checked and applied in one UI step: nothing can change the tab between.
    if let Some(guard) = &guard {
        guard.check(Some(&tab))?;
    }
    let workspace = handle.window_id().as_u64();
    let viewer = handle
        .read(cx)
        .map_err(|_| "The window has closed.".to_owned())?
        .agent_tabs()
        .1
        .into_iter()
        .find(|(t, ..)| **t == id)
        .map(|(.., v)| v.clone())
        .ok_or_else(|| format!("Tab {id} is not open."))?;
    match command {
        Command::ActivateTab { .. } => {
            handle
                .update(cx, |w, window, cx| w.activate_tab(&id, window, cx))
                .map_err(|_| "The window has closed.".to_owned())?;
            Ok((
                Outcome {
                    result: json!({"ok": true, "activeTabId": id, "windowId": workspace}),
                    successor: None,
                },
                None,
            ))
        }
        Command::GoToPage { page, .. } => {
            let moved = viewer.update(cx, |v, cx| v.agent_go_to_page(page, cx));
            if !moved {
                return Err(format!("Page {page} is not in tab {id}."));
            }
            Ok((
                Outcome {
                    result: json!({"ok": true, "tabId": id, "page": page}),
                    successor: None,
                },
                None,
            ))
        }
        Command::Save { .. } => {
            if !tab.dirty {
                return Ok((
                    Outcome {
                        result: json!({"ok": true, "saved": false, "reason": "There are no pending edits to save."}),
                        successor: None,
                    },
                    None,
                ));
            }
            viewer.update(cx, |v, cx| v.agent_save(cx));
            Ok((
                Outcome {
                    result: json!({"ok": true, "saved": true, "tabId": id}),
                    successor: None,
                },
                Some((workspace, id)),
            ))
        }
    }
}

/// The text of one page from the engine's text query, in reading order.
fn page_text(data: &serde_json::Value) -> String {
    let mut text = String::new();
    for item in data["content"]["items"].as_array().into_iter().flatten() {
        if let Some(s) = item["str"].as_str() {
            text.push_str(s);
        }
        if item["hasEOL"] == true {
            text.push('\n');
        }
    }
    text
}

impl Workspace for Bridge {
    fn view(&self, window: Option<u64>, cancel: &Cancel) -> Result<WorkspaceView, String> {
        self.call(cancel, move |cx| {
            view_of(target(window, cx)?, cx).map(|(v, _)| v)
        })
    }

    fn run(
        &self,
        window: Option<u64>,
        command: Command,
        guard: Option<Guard>,
        cancel: &Cancel,
    ) -> Result<Outcome, String> {
        let (outcome, saving) = self.call(cancel, move |cx| run(window, command, guard, cx))?;
        let Some((window, tab)) = saving else {
            return Ok(outcome);
        };
        // A Save runs on its own; its successor is the revision it committed.
        // Clean and idle: it landed. Still dirty once it stopped (or after a
        // second without starting): it was refused or failed.
        let deadline = Instant::now() + SAVE_TIMEOUT;
        let begun = Instant::now();
        let mut seen_saving = false;
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let view = self.view(Some(window), cancel)?;
            let current = view
                .tab(&tab)
                .cloned()
                .ok_or("The saved tab closed before its Save finished.")?;
            seen_saving |= current.saving;
            if !current.saving && !current.dirty {
                return Ok(Outcome {
                    result: outcome.result,
                    successor: Some(current.guard()),
                });
            }
            if !current.saving && (seen_saving || begun.elapsed() > Duration::from_secs(1)) {
                return Err(
                    "The Save did not complete; re-read the document before reporting it saved."
                        .into(),
                );
            }
            if Instant::now() > deadline {
                return Err(
                    "The Save is still running; re-read the document before reporting it saved."
                        .into(),
                );
            }
        }
    }

    fn read_pages(
        &self,
        tab: &TabView,
        pages: &[u64],
        max_chars: usize,
        cancel: &Cancel,
    ) -> Result<Vec<(u64, String)>, String> {
        let id = tab.tab_id.clone();
        let guard = tab.guard();
        let read = self.call(cancel, move |cx| {
            for handle in session::workspaces(cx) {
                let (view, reads) = view_of(handle, cx)?;
                if let Some(live) = view.tab(&id) {
                    guard.check(Some(live))?;
                    return reads
                        .into_iter()
                        .find(|(t, _)| *t == id)
                        .and_then(|(_, r)| r)
                        .ok_or_else(|| {
                            format!("Tab {id} does not expose a readable PDF path yet.")
                        });
                }
            }
            Err(format!("Tab {id} is not open."))
        })?;
        let (path, revision) = read;
        let mut reader =
            crate::session::Session::open(path, revision).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for (generation, page) in pages.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err("MCP HTTP request was aborted.".into());
            }
            let generation = generation as u64 + 1;
            reader
                .read_viewer_data(generation, crate::selection::text_query(*page as u32))
                .map_err(|e| e.to_string())?;
            let text = match reader.next(READ_TIMEOUT) {
                Some(Ok(crate::engine::Reply::Data {
                    data: Some(data), ..
                })) => page_text(&data),
                Some(Ok(crate::engine::Reply::Failed { error, .. })) => {
                    return Err(error.to_string());
                }
                Some(Err(error)) => return Err(error.to_string()),
                _ => String::new(),
            };
            out.push((*page, text.chars().take(max_chars.max(1)).collect()));
        }
        let _ = reader.close();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn page_text_keeps_engine_order_and_line_ends() {
        let data = serde_json::json!({"content": {"items": [
            {"str": "Ab", "hasEOL": false}, {"str": "laut", "hasEOL": true}, {"type": "beginMarkedContent"},
            {"str": "Zweite", "hasEOL": false}]}});
        assert_eq!(super::page_text(&data), "Ablaut\nZweite");
    }
}
