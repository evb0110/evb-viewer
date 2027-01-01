//! The MCP servers' request threads reach the windows only through this
//! bridge: each job runs on the UI thread, which checks a command's guard
//! against the live tab in the same step that applies it. Page text is read
//! off the UI thread from the revision the view shows, by a short-lived
//! engine reader.
use super::{
    http::Cancel,
    limits::{JOB_DISPATCH_TIMEOUT as JOB_TIMEOUT, READ_TIMEOUT, SAVE_TIMEOUT},
    mcp::{DIALOG, PASSIVE, VISUAL},
    scope::Turn,
    workspace::{
        Command, Failure, Guard, Kind, Outcome, PageTextRead, PaneView, SearchWindow, TabView,
        Workspace, WorkspaceView,
    },
};
use crate::{
    engine,
    ocr::{
        chooser::{Pages, Policy, Settings},
        run::engine_options,
    },
    pilot_edit::Commit,
    viewport::{
        AgentSaveAnswer,
        agent::{AgentRead, Poll, Run, Wait, completed, nothing_to_save},
    },
    workspace::{session, window::WorkspaceHandle},
};
use futures::channel::mpsc::UnboundedSender;
use gpui::App;
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

pub type Job = Box<dyn FnOnce(&mut App) + Send>;
/// Each tab's id and the bytes its view reads at which engine revision.
type Reads = Vec<(String, Option<AgentRead>)>;

/// Actions answered as `read_resource` is: the resource, without the action's envelope.
const RESOURCES: &[&str] = &[
    "toc.read",
    "bookmarks.read",
    "annotation.list",
    "annotation.list_notes",
    "document.read_opening_page",
];

/// What a command leaves to finish after its UI step.
enum Follow {
    Save(Wait),
    /// An action that runs on: polled until it answers.
    Wait(Started, Wait),
    /// Nothing ran yet: the user is asked whether these removals may go into the file.
    Ask(Vec<(u64, u32)>, AgentSaveAnswer),
}

const NOT_CONFIRMED: &str = "The user did not confirm this Save, which would take pages or the password protection from the file. Nothing was saved, and the edits are still open. Do not retry unless the user asks for it.";

/// An action that goes on after its UI step, and what the document says of it.
struct Started {
    window: u64,
    id: String,
    /// What the document said after the step that started the action.
    guard: Guard,
    /// That step already changed the document.
    changed: bool,
    /// Where an action that changes the document records its commit.
    commit: Option<Commit>,
}

impl Started {
    /// What the document says by the action's own doing. Others may edit while it runs, so only its
    /// recorded commit tells, and only when that came straight after what the turn knew.
    fn successor(&self) -> Option<Guard> {
        let content = |value: u64| Some(value.to_string());
        self.commit
            .as_ref()
            .and_then(|commit| commit.get())
            .filter(|change| content(change.before) == self.guard.content)
            .map(|change| Guard {
                content: content(change.after),
                ..self.guard.clone()
            })
            .or_else(|| self.changed.then(|| self.guard.clone()))
    }
}

/// The request went away: what it asked for may have been done.
const CLOSED: &str = "Connection closed. Result unknown. Check the document before retrying.";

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
        let ended = cancel.clone();
        self.jobs
            .unbounded_send(Box::new(move |cx| {
                // The access can end while the job waits for its turn.
                let _ = send.send(if ended.is_cancelled() {
                    Err(CLOSED.into())
                } else {
                    job(cx)
                });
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
                        return Err(CLOSED.into());
                    }
                    if Instant::now() > deadline {
                        return Err("EVB Viewer did not answer in time. Result unknown. Check the document before retrying.".into());
                    }
                }
            }
        }
    }
}

/// The window an external caller means: the given one, else the front one.
fn target(window: Option<u64>, cx: &App) -> Result<WorkspaceHandle, String> {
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
pub fn view_of(handle: WorkspaceHandle, cx: &App) -> Result<(WorkspaceView, Reads), String> {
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
            picture_source: state.picture_source,
            kind,
            undo: state.undo,
            dirty: state.dirty,
            saving: state.saving,
            opening: state.opening,
            open_error: state.failed,
            current_page: state.current_page,
            total_pages: state.page_count,
            page_labels: state.page_labels,
            instance: state.instance,
            content: state.content,
            reopening: state.reopening,
        });
    }
    Ok((view, reads))
}

/// `runAgentAction`'s answer with `runCommand`'s fields, read from the view after the action. Its window can
/// have closed since, which leaves out what only the view tells.
fn envelope(id: &str, tab: &str, value: Value, after: Option<&WorkspaceView>) -> Value {
    let mut out = Map::new();
    let live = after.and_then(|after| after.tab(tab));
    if !RESOURCES.contains(&id) {
        out.insert("ok".into(), true.into());
        out.insert("actionId".into(), id.into());
        out.insert("tabId".into(), tab.into());
        out.insert(
            "currentPage".into(),
            json!(live.and_then(|t| t.current_page)),
        );
        out.insert("totalPages".into(), json!(live.and_then(|t| t.total_pages)));
    }
    if let Value::Object(value) = value {
        out.extend(value);
    }
    if let Some(after) = after {
        out.insert("activePaneId".into(), json!(after.active_pane));
        out.insert("activeTabId".into(), json!(after.active_tab));
    }
    out.insert("targetTabId".into(), tab.into());
    Value::Object(out)
}

/// The answer of an action that has ended. Its work is done even if the reader has closed the window since.
pub(crate) fn ended(
    window: u64,
    id: &str,
    tab: &str,
    value: Value,
    cx: &App,
) -> Result<Value, String> {
    let after = target(Some(window), cx).and_then(|handle| view_of(handle, cx));
    let after = after.ok().map(|(view, _)| view);
    Ok(envelope(id, tab, value, after.as_ref()))
}

const RESTARTING: &str = "EVB Viewer is restarting to install an update. Nothing was changed.";

fn command_mutates(command: &Command) -> bool {
    match command {
        Command::Save { .. } => true,
        Command::ActivateTab { .. } | Command::GoToPage { .. } => false,
        Command::Action {
            id, dry_run, edits, ..
        } => !dry_run && (*edits || !PASSIVE.contains(&id.as_str())),
    }
}

/// Runs `command`, or answers `None` while a Save of the document lands: a change waits for it as the
/// user's next change does. The user agreed to the removals in `confirmed`.
fn run(
    window: Option<u64>,
    command: Command,
    guard: Option<Guard>,
    turn: &Turn,
    confirmed: &[(u64, u32)],
    cx: &mut App,
) -> Result<Option<(Outcome, Option<Follow>)>, Failure> {
    if crate::application::update::sealed(cx) && command_mutates(&command) {
        return Err(RESTARTING.into());
    }
    let handle = target(window, cx)?;
    let (view, _) = view_of(handle, cx)?;
    let id = command
        .tab()
        .map(str::to_owned)
        .or_else(|| view.active_tab.clone())
        .ok_or("No active tab is available.")?;
    let tab = view
        .tab(&id)
        .cloned()
        .ok_or_else(|| format!("Tab {id} is not open."))?;
    // Checked and applied in one UI step: nothing can change the tab between.
    if let Some(guard) = &guard {
        guard.check(Some(&tab), &command)?;
    }
    if turn.over() {
        return Err("The turn has ended. Nothing was saved or changed.".into());
    }
    if tab.reopening || (tab.saving && command.edits()) {
        return Ok(None);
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
    let shown = view
        .panes
        .iter()
        .any(|p| p.active_tab.as_deref() == Some(id.as_str()));
    let active = view.active_tab.as_deref() == Some(id.as_str());
    if turn.leave_unsaved()
        && (command.saves_over()
            || matches!(&command, Command::Action { id, dry_run: false, .. } if id == "file.save_as"))
    {
        return Err("This request requires leaving changes unsaved for the reader to review. Nothing was saved.".into());
    }
    if command.saves_over() {
        let writes = tab.dirty || !matches!(command, Command::Save { .. });
        if writes && viewer.read(cx).ocr_reading(cx) {
            return Err(format!(
                "OCR is running in tab {id}, and saving now would make its result unusable. Wait for OCR to finish or cancel it first."
            )
            .into());
        }
        let removals = viewer.read(cx).agent_removals(cx);
        let unprotected = viewer.read(cx).saves_unprotected(&command, cx);
        if unprotected || (!removals.is_empty() && removals != confirmed) {
            if turn.scoped() && !(active && shown) {
                return Err(format!(
                    "This Save would take pages or the password protection from the file, so the user is asked first. That requires tab {id} to be the active tab. Nothing was saved. Switch to this tab and retry."
                )
                .into());
            }
            let pages = removals.iter().map(|(_, pages)| *pages as usize).sum();
            let answer = handle
                .update(cx, |w, window, cx| {
                    if !active {
                        w.activate_tab(&id, window, cx);
                    }
                    viewer.update(cx, |v, cx| v.ask_agent_save(pages, unprotected, window, cx))
                })
                .map_err(|_| "The window has closed.".to_owned())??;
            let nothing = Outcome {
                result: Value::Null,
                successor: None,
            };
            return Ok(Some((nothing, Some(Follow::Ask(removals, answer)))));
        }
    }
    let ran = match command {
        Command::Action {
            id: action,
            input,
            dry_run,
            scoped,
            ..
        } => {
            let passive = dry_run || PASSIVE.contains(&action.as_str());
            if scoped && !passive {
                if DIALOG.contains(&action.as_str()) && !(active && shown) {
                    return Err(format!(
                        "Action \"{action}\" requires tab {id} to be the active tab so its dialog can be presented. Switch to this tab and retry."
                    )
                    .into());
                }
                if VISUAL.contains(&action.as_str()) && !shown {
                    return Err(format!(
                        "Action \"{action}\" requires tab {id} to be visible. Switch to this tab and retry."
                    )
                    .into());
                }
            }
            // An external client's action brings its tab to the front first (`activateTabForAgent`).
            if !scoped && !passive && !active {
                handle
                    .update(cx, |w, window, cx| w.activate_tab(&id, window, cx))
                    .map_err(|_| "The window has closed.".to_owned())?;
            }
            let input = input.as_object().cloned().unwrap_or_default();
            let ran = handle
                .update(cx, |_, window, cx| {
                    viewer.update(cx, |v, cx| {
                        v.agent_action_for_turn(&action, &input, dry_run, turn, window, cx)
                    })
                })
                .map_err(|_| "The window has closed.".to_owned())?;
            // Nothing else ran in this step: what changed in it is the action's own doing.
            let (after, _) = view_of(handle, cx)?;
            let guard = after.tab(&id).map_or_else(|| tab.guard(), TabView::guard);
            let changed = guard != tab.guard();
            let successor = changed.then(|| guard.clone());
            let (wait, commit) = match ran {
                Err(message) => return Err(Failure { message, successor }),
                Ok(Run::Done(value)) => {
                    let result = envelope(&action, &id, value, Some(&after));
                    return Ok(Some((Outcome { result, successor }, None)));
                }
                Ok(Run::Wait(wait)) => (wait, None),
                Ok(Run::Change(wait, commit)) => (wait, Some(commit)),
            };
            Ok((
                Outcome {
                    result: Value::Null,
                    successor: None,
                },
                Some(Follow::Wait(
                    Started {
                        window: workspace,
                        id: action,
                        guard,
                        changed,
                        commit,
                    },
                    wait,
                )),
            ))
        }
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
                return Err(format!("Cannot show page {page} in tab {id}. Check the page number and close Scan Cleanup.").into());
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
                return Ok(Some((
                    Outcome {
                        result: completed(json!({"ok": true}), nothing_to_save()),
                        successor: None,
                    },
                    None,
                )));
            }
            let wait = handle
                .update(cx, |_, window, cx| {
                    viewer.update(cx, |v, cx| v.agent_save(turn, window, cx))
                })
                .map_err(|_| "The window has closed.".to_owned())?;
            Ok((
                Outcome {
                    result: json!({"ok": true, "saved": true, "tabId": id}),
                    successor: None,
                },
                Some(Follow::Save(wait)),
            ))
        }
    };
    ran.map(Some)
}

impl Bridge {
    /// Waits for the user's answer. No answer, a turn that ended and a request that went away are a No;
    /// the question then closes with `answer`.
    fn confirmed(&self, mut answer: AgentSaveAnswer, turn: &Turn, cancel: &Cancel) -> bool {
        let deadline = Instant::now() + SAVE_TIMEOUT;
        while !turn.over() && !cancel.is_cancelled() && Instant::now() < deadline {
            if let Some(yes) = answer.get() {
                return yes;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Polls an action that runs on, on the UI thread, until it answers, the request goes away
    /// or the wait times out. Its answer goes through `finish`. Only an explicit stop command cancels the document work.
    fn wait(
        &self,
        id: &str,
        wait: Wait,
        cancel: &Cancel,
        finish: impl Fn(Value, &mut App) -> Result<Value, String> + Clone + Send + 'static,
    ) -> Result<Value, String> {
        let Wait { mut poll, timeout } = wait;
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_cancelled() {
                return Err(CLOSED.into());
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "Result unknown: {id} did not answer before the deadline. Check the document before retrying."
                ));
            }
            let finish = finish.clone();
            let (back, answer): (Poll, Option<Result<Value, String>>) =
                self.call(cancel, move |cx| {
                    let answer = poll(cx).map(|end| finish(end?, cx));
                    Ok((poll, answer))
                })?;
            poll = back;
            if let Some(answer) = answer {
                return answer;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The text and completeness status of one page from the engine's text query.
fn parse_page_text(page: u64, data: Option<&serde_json::Value>) -> PageTextRead {
    use crate::selection::copy::{CopyPage, whole_page};
    if let Some(data) = data
        && data["op"] == "page-text"
    {
        let text = crate::search::djvu_zones(&data["value"])
            .printed
            .replace(['\x0b', '\x1d', '\x1f'], "\n");
        return PageTextRead {
            page,
            text,
            text_unavailable: false,
            incomplete_text: false,
        };
    }
    let Some(CopyPage { text, incomplete }) = data.and_then(|d| whole_page(d).ok()) else {
        return PageTextRead {
            page,
            text: String::new(),
            text_unavailable: true,
            incomplete_text: false,
        };
    };
    let text_unavailable = incomplete && text.trim().is_empty();
    PageTextRead {
        page,
        text,
        text_unavailable,
        incomplete_text: incomplete && !text_unavailable,
    }
}

fn has_readable_page_content(data: &serde_json::Value) -> bool {
    !parse_page_text(0, Some(data)).text_unavailable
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
        turn: &Turn,
        cancel: &Cancel,
    ) -> Result<Outcome, Failure> {
        let mut deadline = Instant::now() + SAVE_TIMEOUT;
        let mut confirmed = Vec::new();
        let (outcome, follow) = loop {
            let (command, guard, turn_now, agreed) = (
                command.clone(),
                guard.clone(),
                turn.clone(),
                confirmed.clone(),
            );
            match self.call(cancel, move |cx| {
                Ok(run(window, command, guard, &turn_now, &agreed, cx))
            })?? {
                Some((_, Some(Follow::Ask(removals, answer)))) => {
                    if !self.confirmed(answer, turn, cancel) {
                        return Err(NOT_CONFIRMED.into());
                    }
                    confirmed = removals;
                    deadline = Instant::now() + SAVE_TIMEOUT;
                    continue;
                }
                Some(ran) => break ran,
                None => {}
            }
            if Instant::now() > deadline {
                return Err("The document is still being saved. Repeat the request later.".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        match follow {
            None => Ok(outcome),
            Some(Follow::Ask(..)) => unreachable!("answered above"),
            Some(Follow::Save(wait)) => {
                let started = outcome.result;
                let result = self.wait("Save", wait, cancel, move |end, _| {
                    Ok(completed(started.clone(), end))
                })?;
                Ok(Outcome {
                    result,
                    successor: None,
                })
            }
            Some(Follow::Wait(started, wait)) => {
                let (window, id) = (started.window, started.id.clone());
                let tab = started.guard.tab_id.clone();
                let answer = self.wait(&started.id, wait, cancel, move |end, cx| {
                    ended(window, &id, &tab, end, cx)
                });
                let successor = started.successor();
                match answer {
                    Ok(result) => Ok(Outcome { result, successor }),
                    Err(message) => Err(Failure { message, successor }),
                }
            }
        }
    }

    fn needs_ocr(&self, tab: &TabView, cancel: &Cancel) -> Result<bool, String> {
        let pages = Pages::All {
            count: tab.total_pages.unwrap_or(0) as u32,
        };
        let settings = Settings {
            policy: Policy::MissingOnly,
            ..Default::default()
        };
        self.read(tab, cancel, |target| {
            let AgentRead::Pdf { path, revision } = target else {
                return Ok(false);
            };
            let scratch = engine::Scratch::create().map_err(|e| e.to_string())?;
            let job = engine_options(&pages, &settings, &[], true);
            let stopped = || cancel.is_cancelled();
            let result = engine::run_cancellable(&[&path], &scratch, job, &stopped, |_, _| {})
                .map_err(|e| e.to_string())?;
            if engine::file_revision(&path).map_err(|e| e.to_string())? != revision {
                return Err("The document changed during OCR inspection.".into());
            }
            match result.report["outcome"].as_str() {
                Some("selected") => Ok(true),
                Some("no-pages-to-process") => Ok(false),
                _ => Err("Could not determine which pages need OCR.".into()),
            }
        })
    }

    fn read_pages(
        &self,
        tab: &TabView,
        pages: &[u64],
        cancel: &Cancel,
    ) -> Result<Vec<PageTextRead>, String> {
        self.read(tab, cancel, |target| match target {
            AgentRead::Pdf { path, revision } => {
                read_pages_from_file(path, revision, pages, cancel)
            }
            AgentRead::Djvu {
                grant,
                revision,
                components,
            } => read_djvu_pages_from_file(&grant, revision, &components, pages, cancel),
        })
    }

    fn read_page_data(
        &self,
        tab: &TabView,
        page: u64,
        cancel: &Cancel,
    ) -> Result<serde_json::Value, String> {
        self.read(tab, cancel, |target| match target {
            AgentRead::Pdf { path, revision } => {
                read_page_data_from_file(path, revision, page, cancel)
            }
            AgentRead::Djvu { .. } => Err(format!(
                "Tab {} is a djvu document; convert/open it as PDF first.",
                tab.tab_id
            )),
        })
    }

    fn search(
        &self,
        tab: &TabView,
        query: crate::search::Query,
        pages: Option<&[u32]>,
        range: std::ops::Range<usize>,
        cancel: &Cancel,
    ) -> Result<SearchWindow, String> {
        self.read(tab, cancel, |_| {
            let (worker, events) = self.search_subscription(tab, cancel)?;
            run_search(worker, events, query.clone(), pages, range.clone(), cancel)
        })
    }
}

fn next_raw_reply(
    reader: &mut crate::session::Session,
    cancel: &Cancel,
    timeout: Duration,
    context: &str,
) -> Result<crate::engine::Reply, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.is_cancelled() {
            return Err("MCP HTTP request was aborted.".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("Timed out while {context}."));
        }
        let slice = remaining.min(Duration::from_millis(80));
        if let Some(reply) = reader.next(slice) {
            return reply.map_err(|error| error.to_string());
        }
    }
}

fn next_reply(
    reader: &mut crate::session::Session,
    cancel: &Cancel,
    timeout: Duration,
    context: &str,
) -> Result<crate::engine::Reply, String> {
    match next_raw_reply(reader, cancel, timeout, context)? {
        crate::engine::Reply::Failed { error, .. } => Err(error.to_string()),
        reply => Ok(reply),
    }
}

fn wait_opened(
    reader: &mut crate::session::Session,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<(), String> {
    match next_reply(reader, cancel, timeout, "opening PDF")? {
        crate::engine::Reply::Opened => Ok(()),
        _ => Err("Unexpected engine reply while opening PDF.".into()),
    }
}

fn open_reader(
    path: PathBuf,
    revision: String,
    cancel: &Cancel,
) -> Result<crate::session::Session, String> {
    let mut reader = crate::session::Session::open(path, revision).map_err(|e| e.to_string())?;
    if let Err(error) = wait_opened(&mut reader, cancel, READ_TIMEOUT) {
        let _ = reader.close();
        return Err(error);
    }
    Ok(reader)
}

fn receive_page_data(
    reader: &mut crate::session::Session,
    generation: u64,
    page: u64,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<Option<serde_json::Value>, String> {
    match next_reply(reader, cancel, timeout, &format!("reading page {page}"))? {
        crate::engine::Reply::Data {
            generation: got,
            data,
            ..
        } if got == generation => Ok(data),
        _ => Err(format!(
            "Unexpected engine reply while reading page {page}."
        )),
    }
}

/// The engine's text query reply for one page; `None` when the engine reports no text data.
fn page_data(
    reader: &mut crate::session::Session,
    generation: u64,
    page: u64,
    cancel: &Cancel,
) -> Result<Option<serde_json::Value>, String> {
    reader
        .read_viewer_data(generation, crate::selection::text_query(page as u32))
        .map_err(|e| e.to_string())?;
    receive_page_data(reader, generation, page, cancel, READ_TIMEOUT)
}

fn read_pages_from_file(
    path: PathBuf,
    revision: String,
    pages: &[u64],
    cancel: &Cancel,
) -> Result<Vec<PageTextRead>, String> {
    let mut reader = open_reader(path, revision, cancel)?;
    let mut out = Vec::new();
    for (generation, page) in pages.iter().enumerate() {
        if cancel.is_cancelled() {
            let _ = reader.close();
            return Err("MCP HTTP request was aborted.".into());
        }
        let read = match page_data(&mut reader, generation as u64 + 1, *page, cancel) {
            Ok(data) => parse_page_text(*page, data.as_ref()),
            Err(error) => {
                let _ = reader.close();
                return Err(error);
            }
        };
        out.push(read);
    }
    let _ = reader.close();
    Ok(out)
}

fn open_djvu_reader(
    grant: &crate::application::grant::Grant,
    revision: String,
    components: &[(crate::engine::ComponentGrant, String)],
    cancel: &Cancel,
) -> Result<crate::session::Session, String> {
    crate::djvu::recheck(grant, components).map_err(|e| e.to_string())?;
    let mut reader = crate::session::Session::open_with_components(
        grant.path.clone(),
        revision,
        components
            .iter()
            .map(|(component, _)| component.clone())
            .collect(),
    )
    .map_err(|e| e.to_string())?;
    let opened = match next_reply(&mut reader, cancel, READ_TIMEOUT, "opening DjVu") {
        Ok(crate::engine::Reply::DjvuOpened(_)) => Ok(()),
        Ok(_) => Err("Unexpected engine reply while opening DjVu.".into()),
        Err(error) => Err(error),
    };
    if let Err(error) = opened {
        let _ = reader.close();
        return Err(error);
    }
    if let Err(error) = crate::djvu::recheck(grant, components) {
        let _ = reader.close();
        return Err(error.to_string());
    }
    Ok(reader)
}

fn receive_djvu_page_data(
    reader: &mut crate::session::Session,
    generation: u64,
    page: u64,
    cancel: &Cancel,
    timeout: Duration,
    recheck: impl FnOnce() -> Result<(), String>,
) -> Result<Option<serde_json::Value>, String> {
    match next_raw_reply(reader, cancel, timeout, &format!("reading page {page}"))? {
        crate::engine::Reply::Data {
            generation: got,
            data,
            ..
        } if got == generation => Ok(data),
        crate::engine::Reply::Failed {
            generation: Some(got),
            error,
        } if got == generation => {
            if error.code == "stale-revision" {
                return Err(error.to_string());
            }
            recheck()?;
            Ok(None)
        }
        crate::engine::Reply::Failed { error, .. } => Err(error.to_string()),
        _ => Err(format!(
            "Unexpected engine reply while reading page {page}."
        )),
    }
}

fn read_djvu_pages_from_file(
    grant: &crate::application::grant::Grant,
    revision: String,
    components: &[(crate::engine::ComponentGrant, String)],
    pages: &[u64],
    cancel: &Cancel,
) -> Result<Vec<PageTextRead>, String> {
    let mut reader = open_djvu_reader(grant, revision, components, cancel)?;
    let mut out = Vec::new();
    for (generation, page) in pages.iter().enumerate() {
        if cancel.is_cancelled() {
            let _ = reader.close();
            return Err("MCP HTTP request was aborted.".into());
        }
        let request_id = generation as u64 + 1;
        if let Err(error) =
            reader.read_djvu(request_id, crate::selection::djvu_text_query(*page as u32))
        {
            let _ = reader.close();
            return Err(error.to_string());
        }
        let read = match receive_djvu_page_data(
            &mut reader,
            request_id,
            *page,
            cancel,
            READ_TIMEOUT,
            || crate::djvu::recheck(grant, components).map_err(|e| e.to_string()),
        ) {
            Ok(data) => parse_page_text(*page, data.as_ref()),
            Err(error) => {
                let _ = reader.close();
                return Err(error);
            }
        };
        out.push(read);
    }
    let _ = reader.close();
    crate::djvu::recheck(grant, components).map_err(|e| e.to_string())?;
    Ok(out)
}

fn read_page_data_from_file(
    path: PathBuf,
    revision: String,
    page: u64,
    cancel: &Cancel,
) -> Result<serde_json::Value, String> {
    let mut reader = open_reader(path, revision, cancel)?;
    let data = page_data(&mut reader, 1, page, cancel);
    let _ = reader.close();
    data?
        .filter(has_readable_page_content)
        .ok_or_else(|| format!("Page {page} has no readable text."))
}

fn run_search(
    worker: crate::search::Search,
    mut events: futures::channel::mpsc::UnboundedReceiver<crate::search::Event>,
    query: crate::search::Query,
    pages: Option<&[u32]>,
    range: std::ops::Range<usize>,
    cancel: &Cancel,
) -> Result<SearchWindow, String> {
    let allowed: Option<std::collections::BTreeSet<u32>> =
        pages.map(|list| list.iter().copied().collect());
    let max_page = allowed
        .as_ref()
        .and_then(|set| set.iter().next_back().copied());
    let mut results = Vec::new();
    let mut offset = 0usize;
    let mut generation = 0u64;
    let mut total_available = 0;
    let mut search_truncated = false;
    let mut coverage = None;
    loop {
        generation += 1;
        worker.query(crate::search::Request {
            generation,
            query: query.clone(),
            offset: crate::search::Offset::At(offset),
        });
        let window = loop {
            if cancel.is_cancelled() {
                worker.cancel();
                return Err("MCP HTTP request was aborted.".into());
            }
            match events.try_recv() {
                Ok(crate::search::Event::Results {
                    generation: got,
                    provisional: false,
                    window,
                    ..
                }) if got == generation => break window,
                Ok(crate::search::Event::Failed {
                    generation: got,
                    message,
                }) if got == generation => return Err(message.message),
                Ok(_) => {}
                Err(error) if error.is_closed() => {
                    return Err("Search ended without a reply.".into());
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        if window.coverage.is_some() {
            coverage = window.coverage;
        }
        let window_len = window.results.len();
        let mut past_scope = false;
        for hit in window.results {
            if let Some(max) = max_page
                && hit.page_number > max
            {
                past_scope = true;
                break;
            }
            if let Some(set) = &allowed
                && !set.contains(&hit.page_number)
            {
                continue;
            }
            if total_available >= range.start {
                results.push(hit);
            }
            total_available += 1;
        }
        if total_available > range.end {
            search_truncated = window.truncated;
            break;
        }
        if past_scope || !window.truncated || window_len == 0 {
            break;
        }
        offset += window_len;
    }
    Ok(SearchWindow {
        results,
        total_available,
        truncated: search_truncated,
        coverage,
    })
}

impl Bridge {
    /// Reads the bytes the tab's view shows, once more when a Save replaced them meanwhile.
    fn read<T>(
        &self,
        tab: &TabView,
        cancel: &Cancel,
        mut read: impl FnMut(AgentRead) -> Result<T, String>,
    ) -> Result<T, String> {
        let target = self.reader_target(tab, cancel)?;
        let answer = read(target.clone());
        if answer.is_ok() || cancel.is_cancelled() {
            return answer;
        }
        let current = self.reader_target(tab, cancel)?;
        if current.same_target(&target) {
            return answer;
        }
        read(current)
    }

    /// Subscribes to the tab's shared `crate::search::Pool`.
    fn search_subscription(
        &self,
        tab: &TabView,
        cancel: &Cancel,
    ) -> Result<
        (
            crate::search::Search,
            futures::channel::mpsc::UnboundedReceiver<crate::search::Event>,
        ),
        String,
    > {
        let id = tab.tab_id.clone();
        let guard = tab.guard();
        self.call(cancel, move |cx| {
            for handle in session::workspaces(cx) {
                let (view, _) = view_of(handle, cx)?;
                if let Some(live) = view.tab(&id) {
                    guard.check_document(Some(live))?;
                    let viewer = handle
                        .read(cx)
                        .map_err(|_| "The window has closed.".to_owned())?
                        .agent_tabs()
                        .1
                        .into_iter()
                        .find(|(t, ..)| **t == id)
                        .map(|(.., v)| v.clone())
                        .ok_or_else(|| format!("Tab {id} is not open."))?;
                    return crate::viewport::Viewer::agent_search(&viewer, cx);
                }
            }
            Err(format!("Tab {id} is not open."))
        })
    }

    /// The bytes the tab's view shows and their revision, once the view has read them after a Save.
    fn reader_target(&self, tab: &TabView, cancel: &Cancel) -> Result<AgentRead, String> {
        let deadline = Instant::now() + READ_TIMEOUT;
        loop {
            let id = tab.tab_id.clone();
            let guard = tab.guard();
            let target = self.call(cancel, move |cx| {
                for handle in session::workspaces(cx) {
                    let (view, reads) = view_of(handle, cx)?;
                    if let Some(live) = view.tab(&id) {
                        guard.check_document(Some(live))?;
                        if live.reopening {
                            return Ok(None);
                        }
                        return reads
                            .into_iter()
                            .find(|(t, _)| *t == id)
                            .and_then(|(_, r)| r)
                            .map(Some)
                            .ok_or_else(|| {
                                format!("Tab {id} does not expose a readable document path yet.")
                            });
                    }
                }
                Err(format!("Tab {id} is not open."))
            })?;
            if let Some(target) = target {
                return Ok(target);
            }
            if Instant::now() > deadline {
                return Err(
                    "The document is still being opened after a Save. Repeat the request later."
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Error, Reply};
    use crate::{pilot_edit::Committed, session::Session};

    #[test]
    fn parse_page_text_keeps_order_and_flags_unsupported_or_unmapped_pages() {
        let data = serde_json::json!({"content": {"items": [
            {"str": "Ab", "hasEOL": false}, {"str": "laut", "hasEOL": true}, {"type": "beginMarkedContent"},
            {"str": "Zweite", "hasEOL": false}]}});
        assert_eq!(
            super::parse_page_text(1, Some(&data)),
            PageTextRead {
                page: 1,
                text: "Ablaut\nZweite".into(),
                text_unavailable: false,
                incomplete_text: false,
            }
        );

        let unsupported = serde_json::json!({"kind": "unsupported"});
        assert_eq!(
            super::parse_page_text(2, Some(&unsupported)),
            PageTextRead {
                page: 2,
                text: String::new(),
                text_unavailable: true,
                incomplete_text: false,
            }
        );
        assert!(!super::has_readable_page_content(&unsupported));

        let unmapped = serde_json::json!({"kind": "text", "content": {
            "items": [{"str": "Partial", "hasEOL": false}],
            "hasUnmappedText": true
        }});
        assert_eq!(
            super::parse_page_text(3, Some(&unmapped)),
            PageTextRead {
                page: 3,
                text: "Partial".into(),
                text_unavailable: false,
                incomplete_text: true,
            }
        );
        assert!(super::has_readable_page_content(&unmapped));

        for flag in [
            "hasUnsupportedActualText",
            "hasUncountedText",
            "unmappedGlyphs",
        ] {
            let mut partial = data.clone();
            partial["content"][flag] = if flag == "unmappedGlyphs" {
                1.into()
            } else {
                true.into()
            };
            assert!(
                super::parse_page_text(3, Some(&partial)).incomplete_text,
                "{flag}"
            );
        }

        let all_unmapped_empty = serde_json::json!({"kind": "text", "content": {
            "items": [{"str": "  ", "hasEOL": true}],
            "hasUnmappedText": true
        }});
        assert_eq!(
            super::parse_page_text(4, Some(&all_unmapped_empty)),
            PageTextRead {
                page: 4,
                text: "  \n".into(),
                text_unavailable: true,
                incomplete_text: false,
            }
        );
        assert!(!super::has_readable_page_content(&all_unmapped_empty));

        let blank_readable = serde_json::json!({"kind": "text", "content": {
            "items": [],
            "hasUnmappedText": false
        }});
        assert_eq!(
            super::parse_page_text(5, Some(&blank_readable)),
            PageTextRead {
                page: 5,
                text: String::new(),
                text_unavailable: false,
                incomplete_text: false,
            }
        );
        assert!(super::has_readable_page_content(&blank_readable));
    }

    #[test]
    fn wait_opened_consumes_opened_and_rejects_failure_unexpected_and_timeout() {
        let cancel = Cancel::default();
        let short = Duration::from_millis(50);

        let mut ok_session = Session::from_replies(vec![Ok(Reply::Opened)]);
        wait_opened(&mut ok_session, &cancel, short).unwrap();

        let mut failed_session = Session::from_replies(vec![Ok(Reply::Failed {
            generation: None,
            error: Error::new("open", "corrupt pdf"),
        })]);
        assert!(
            wait_opened(&mut failed_session, &cancel, short)
                .unwrap_err()
                .contains("corrupt pdf")
        );

        let mut unexpected_session = Session::from_replies(vec![Ok(Reply::Released)]);
        assert!(
            wait_opened(&mut unexpected_session, &cancel, short)
                .unwrap_err()
                .contains("Unexpected engine reply")
        );

        let mut timeout_session = Session::from_replies(vec![]);
        assert!(
            wait_opened(&mut timeout_session, &cancel, short)
                .unwrap_err()
                .contains("Timed out")
        );
    }

    #[test]
    fn receive_page_data_rejects_unexpected_reply_and_timeout_instead_of_returning_blank() {
        let cancel = Cancel::default();
        let short = Duration::from_millis(50);

        // An unconsumed Opened reply or other unexpected reply is an error, not a blank page.
        let mut unexpected = Session::from_replies(vec![Ok(Reply::Opened)]);
        assert!(
            receive_page_data(&mut unexpected, 1, 1, &cancel, short)
                .unwrap_err()
                .contains("Unexpected engine reply")
        );

        let mut timed_out = Session::from_replies(vec![]);
        assert!(
            receive_page_data(&mut timed_out, 1, 1, &cancel, short)
                .unwrap_err()
                .contains("Timed out")
        );

        // Explicit Data { data: None } still represents an empty page.
        let mut empty_data = Session::from_replies(vec![Ok(Reply::Data {
            generation: 1,
            data: None,
            payload: Vec::new(),
        })]);
        assert_eq!(
            receive_page_data(&mut empty_data, 1, 1, &cancel, short).unwrap(),
            None
        );

        // Matching Data { data: Some(...) } returns the page payload.
        let payload =
            serde_json::json!({"content": {"items": [{"str": "Hello", "hasEOL": false}]}});
        let mut valid = Session::from_replies(vec![Ok(Reply::Data {
            generation: 1,
            data: Some(payload.clone()),
            payload: Vec::new(),
        })]);
        assert_eq!(
            receive_page_data(&mut valid, 1, 1, &cancel, short).unwrap(),
            Some(payload)
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_session_reads_first_page_text_and_page_data() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release/packaged-core-smoke.pdf");
        let revision = crate::engine::file_revision(&fixture).unwrap();
        let cancel = Cancel::default();

        let pages = read_pages_from_file(fixture.clone(), revision.clone(), &[1, 2], &cancel)
            .expect("real engine should read pages 1 and 2");
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].page, 1);
        assert!(!pages[0].text_unavailable);
        assert!(
            pages[0]
                .text
                .contains("Packaged smoke searchable text page 1"),
            "first page read must not be blank: {:?}",
            pages[0].text
        );
        assert_eq!(pages[1].page, 2);
        assert!(!pages[1].text_unavailable);
        assert!(
            pages[1]
                .text
                .contains("Packaged smoke searchable text page 2"),
            "second page read must contain page 2 text: {:?}",
            pages[1].text
        );

        let data = read_page_data_from_file(fixture, revision, 1, &cancel)
            .expect("real engine should read page 1 text layer data");
        assert!(
            parse_page_text(1, Some(&data))
                .text
                .contains("Packaged smoke searchable text page 1"),
            "page 1 data must contain page 1 text: {data}"
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_search_finds_ligatures_regex_and_scoped_pages() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/electron/semtext/search.pdf");
        let revision = crate::engine::file_revision(&fixture).unwrap();
        let cancel = Cancel::default();
        let mut pool = crate::search::Pool::default();
        let source = crate::search::Source::Pdf {
            grant: crate::application::grant::Grant::acquire(fixture).unwrap(),
            pages: 2,
        };

        // Ligature normalization: "office" matches "oﬃce".
        let (worker, events) = pool.subscribe(source.clone(), &revision).unwrap();
        let ligature = run_search(
            worker,
            events,
            crate::search::Query {
                text: "office".into(),
                ..Default::default()
            },
            Some(&[1]),
            0..25,
            &cancel,
        )
        .expect("ligature search should succeed");
        assert!(!ligature.results.is_empty());
        assert!(ligature.results.iter().all(|h| h.page_number == 1));

        // Regex search works via crate::search.
        let (worker, events) = pool.subscribe(source, &revision).unwrap();
        let regex_hits = run_search(
            worker,
            events,
            crate::search::Query {
                text: "offi[a-z]+".into(),
                use_regex: true,
                ..Default::default()
            },
            None,
            0..25,
            &cancel,
        )
        .expect("regex search should succeed");
        assert!(!regex_hits.results.is_empty());
        assert_eq!(
            regex_hits.coverage.as_ref().map(|c| c.incomplete_text),
            Some(false)
        );
    }

    /// Synthesizes a 2-page PDF whose page 1 uses `font_count` distinct fonts
    /// (exceeding the engine's 1024-font extraction cap) while page 2 is plain text.
    fn write_many_font_pdf(path: &std::path::Path, font_count: usize) {
        use std::fmt::Write as _;
        let mut objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            String::new(), // placeholder for page 1 (3 0 R)
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F0 6 0 R >> >> /Contents 5 0 R >>".into(),
            "stream\nBT /F0 12 Tf 72 720 Td (ReadableMarker) Tj ET\nendstream".into(),
        ];
        // Fix length of object 5 (page 2 content stream).
        let p2_stream = "BT /F0 12 Tf 72 720 Td (ReadableMarker) Tj ET\n";
        objects[4] = format!(
            "<< /Length {} >>\nstream\n{p2_stream}endstream",
            p2_stream.len()
        );
        let first_font_id = 6;
        let mut font_res = String::new();
        let mut p1_stream = String::from("BT\n");
        for i in 0..font_count {
            let obj_id = first_font_id + i;
            objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
            let _ = write!(font_res, "/F{i} {obj_id} 0 R ");
            let _ = writeln!(p1_stream, "/F{i} 10 Tf 10 700 Td (Font{i:04}) Tj");
        }
        p1_stream.push_str("ET\n");
        let p1_stream_id = first_font_id + font_count;
        objects.push(format!(
            "<< /Length {} >>\nstream\n{p1_stream}endstream",
            p1_stream.len()
        ));
        objects[2] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << {font_res}>> >> /Contents {p1_stream_id} 0 R >>"
        );
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            let _ = write!(pdf, "{} 0 obj\n{body}\nendobj\n", idx + 1);
        }
        let xref = pdf.len();
        let _ = writeln!(pdf, "xref\n0 {}", objects.len() + 1);
        pdf.push_str("0000000000 65535 f \n");
        for off in &offsets[1..] {
            let _ = writeln!(pdf, "{off:010} 00000 n ");
        }
        let _ = write!(
            pdf,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        std::fs::write(path, pdf).unwrap();
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_reports_incomplete_search_and_unavailable_read_past_font_cap() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("many-fonts.pdf");
        write_many_font_pdf(&pdf, 1025);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let cancel = Cancel::default();

        // Page 1 exceeds the 1024-font cap; page 2 remains readable.
        let pages = read_pages_from_file(pdf.clone(), revision.clone(), &[1, 2], &cancel).unwrap();
        assert!(pages[0].text_unavailable);
        assert!(!pages[1].text_unavailable);
        assert!(pages[1].text.contains("ReadableMarker"));
        assert!(read_page_data_from_file(pdf.clone(), revision.clone(), 1, &cancel).is_err());

        // Search reports incomplete coverage instead of silently returning zero hits.
        let mut pool = crate::search::Pool::default();
        let source = crate::search::Source::Pdf {
            grant: crate::application::grant::Grant::acquire(pdf).unwrap(),
            pages: 2,
        };
        let (worker, events) = pool.subscribe(source.clone(), &revision).unwrap();
        let miss = run_search(
            worker,
            events,
            crate::search::Query {
                text: "Font0001".into(),
                ..Default::default()
            },
            None,
            0..25,
            &cancel,
        )
        .unwrap();
        assert!(miss.results.is_empty());
        let cov = miss.coverage.expect("search must carry coverage");
        assert!(cov.incomplete_text);
        assert!(!cov.wordless);
        assert_eq!((cov.pages_scanned, cov.pages_written), (2, 1));
        assert_eq!(cov.missing_text_page_sample, vec![1]);

        let (worker, events) = pool.subscribe(source, &revision).unwrap();
        let hit = run_search(
            worker,
            events,
            crate::search::Query {
                text: "ReadableMarker".into(),
                ..Default::default()
            },
            None,
            0..25,
            &cancel,
        )
        .unwrap();
        assert_eq!(hit.results.len(), 1);
        assert_eq!(hit.results[0].page_number, 2);
        assert!(hit.coverage.unwrap().incomplete_text);
    }

    fn started(changed: bool, commit: Option<Commit>) -> Started {
        Started {
            window: 1,
            id: "page_ops.delete_selected".into(),
            guard: Guard {
                tab_id: "tab-a".into(),
                instance: Some(7),
                content: Some("4".into()),
            },
            changed,
            commit,
        }
    }

    fn content(started: &Started) -> Option<String> {
        started.successor().and_then(|guard| guard.content)
    }

    #[test]
    fn a_turn_follows_only_the_commit_its_own_action_recorded() {
        // An export, a Save As, an action that failed: the document may say anything by now.
        assert_eq!(content(&started(false, None)), None);
        let commit = Commit::default();
        let running = started(false, Some(commit.clone()));
        assert_eq!(content(&running), None, "nothing is committed yet");
        commit
            .set(Committed {
                before: 4,
                after: 5,
            })
            .unwrap();
        assert_eq!(content(&running).as_deref(), Some("5"));
    }

    #[test]
    fn parse_page_text_decodes_djvu_zones_and_receive_djvu_page_data_handles_page_errors() {
        let djvu = serde_json::json!({
            "op": "page-text",
            "value": {
                "text": "Alpha\x1fBeta",
                "zones": [
                    {"type": "word", "lineId": 0, "text": "Alpha", "xmin": 0, "ymin": 0, "xmax": 10, "ymax": 10},
                    {"type": "word", "lineId": 1, "text": "Beta", "xmin": 0, "ymin": 20, "xmax": 10, "ymax": 30}
                ]
            }
        });
        assert_eq!(
            super::parse_page_text(1, Some(&djvu)),
            PageTextRead {
                page: 1,
                text: "Alpha\nBeta".into(),
                text_unavailable: false,
                incomplete_text: false,
            }
        );

        let cancel = Cancel::default();
        let short = Duration::from_millis(50);

        let mut page_failed = Session::from_replies(vec![Ok(Reply::Failed {
            generation: Some(1),
            error: Error::new("djvu", "missing component"),
        })]);
        assert_eq!(
            receive_djvu_page_data(&mut page_failed, 1, 1, &cancel, short, || Ok(())).unwrap(),
            None
        );

        let mut changed = Session::from_replies(vec![Ok(Reply::Failed {
            generation: Some(1),
            error: Error::new("djvu", "missing component"),
        })]);
        assert_eq!(
            receive_djvu_page_data(&mut changed, 1, 1, &cancel, short, || Err(
                "component changed".into()
            ))
            .unwrap_err(),
            "component changed"
        );

        let mut stale = Session::from_replies(vec![Ok(Reply::Failed {
            generation: Some(1),
            error: Error::new("stale-revision", "revision changed"),
        })]);
        assert!(
            receive_djvu_page_data(&mut stale, 1, 1, &cancel, short, || Ok(()))
                .unwrap_err()
                .contains("revision changed")
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_djvu_reads_pages_and_searches_text() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/djvu/sources/search-marker.djvu");
        let grant = crate::application::grant::Grant::acquire(fixture.clone()).unwrap();
        let revision = crate::engine::file_revision(&fixture).unwrap();
        let cancel = Cancel::default();

        let pages = read_djvu_pages_from_file(&grant, revision.clone(), &[], &[1], &cancel)
            .expect("real engine should read DjVu page 1 text");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].page, 1);
        assert!(!pages[0].text_unavailable);
        assert!(
            pages[0].text.contains("MARKER"),
            "DjVu page 1 read must contain fixture text: {:?}",
            pages[0].text
        );

        let mut pool = crate::search::Pool::default();
        let source = crate::search::Source::Djvu {
            grant,
            components: std::sync::Arc::from([]),
            revision: revision.clone(),
        };
        let (worker, events) = pool.subscribe(source, &revision).unwrap();
        let hits = run_search(
            worker,
            events,
            crate::search::Query {
                text: "MARKER".into(),
                ..Default::default()
            },
            None,
            0..25,
            &cancel,
        )
        .expect("DjVu search should succeed");
        assert_eq!(hits.results.len(), 1);
        assert_eq!(hits.results[0].page_number, 1);
    }

    #[test]
    fn a_commit_on_top_of_a_foreign_edit_is_not_followed() {
        let commit = Commit::default();
        commit
            .set(Committed {
                before: 5,
                after: 6,
            })
            .unwrap();
        assert_eq!(content(&started(false, Some(commit.clone()))), None);
        // What the starting step itself changed still is.
        assert_eq!(content(&started(true, Some(commit))).as_deref(), Some("4"));
    }
}
