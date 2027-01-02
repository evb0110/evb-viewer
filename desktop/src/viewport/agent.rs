//! What EVB Assistant and external MCP clients may read and do in one tab
//! view (M23), after `useDocumentWorkspaceAgent.ts`. Kept apart from the
//! viewport's own code: these only read its state or call its existing
//! commands, so an effect is the same undoable, recorded edit a user's is.
mod annotations;
mod jobs;
mod metadata;
mod rotation;

use super::{PilotEdit, Status, Viewer, Zoom};
use crate::assistant::scope::Turn;
use crate::{
    pilot_edit::{Commit, Committed},
    shell::{
        catalog::Command as Reader,
        commands::{Action, Origin},
    },
};
use gpui::{App, Context, Window};
use serde_json::{Map, Value, json};
use std::{path::PathBuf, time::Duration};

/// The open bytes this view reads, at the engine revision it shows.
#[derive(Clone)]
pub enum AgentRead {
    Pdf {
        path: PathBuf,
        revision: String,
    },
    Djvu {
        grant: crate::application::grant::Grant,
        revision: String,
        components: std::sync::Arc<[(crate::engine::ComponentGrant, String)]>,
    },
}

impl PartialEq for AgentRead {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Pdf {
                    path: left_path,
                    revision: left_rev,
                },
                Self::Pdf {
                    path: right_path,
                    revision: right_rev,
                },
            ) => left_path == right_path && left_rev == right_rev,
            (
                Self::Djvu {
                    grant: left_grant,
                    revision: left_rev,
                    components: left_components,
                },
                Self::Djvu {
                    grant: right_grant,
                    revision: right_rev,
                    components: right_components,
                },
            ) => {
                left_grant.same_document(right_grant)
                    && left_grant.version() == right_grant.version()
                    && left_rev == right_rev
                    && left_components == right_components
            }
            _ => false,
        }
    }
}

impl std::fmt::Debug for AgentRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pdf { path, revision } => f
                .debug_struct("Pdf")
                .field("path", path)
                .field("revision", revision)
                .finish(),
            Self::Djvu {
                grant,
                revision,
                components,
            } => f
                .debug_struct("Djvu")
                .field("path", &grant.path)
                .field("version", &grant.version())
                .field("revision", revision)
                .field("components", components)
                .finish(),
        }
    }
}

/// One tab as the agent layer sees it.
pub struct AgentTab {
    pub file_name: Option<String>,
    pub path: Option<PathBuf>,
    pub djvu: bool,
    pub picture_source: bool,
    pub opening: bool,
    pub failed: bool,
    pub undo: Option<String>,
    pub dirty: bool,
    pub saving: bool,
    pub current_page: Option<u64>,
    pub page_count: Option<u64>,
    pub page_labels: Option<crate::page_labels::PageLabels>,
    /// The shared document's key: a replaced document has another.
    pub instance: Option<u64>,
    /// What the document says (`PilotEdit::content`): a Save leaves it alone, the user's edits do not.
    pub content: Option<String>,
    /// The view is reading new bytes of the same document, as after a Save.
    pub reopening: bool,
    /// The bytes this view reads, and the engine revision they have.
    pub read: Option<AgentRead>,
}

/// Asked on the UI thread until it answers: the outcome of an action that runs on after its step.
pub type Poll = Box<dyn FnMut(&mut App) -> Option<Result<Value, String>> + Send>;

/// An action that finishes later: a job, a dialog the user answers, a page operation.
pub struct Wait {
    pub poll: Poll,
    pub timeout: Duration,
}

/// The answer of a Save that was written without the recovered metadata, so its caller neither takes the
/// Save for failed nor repeats it.
pub(super) fn saved_in_part() -> Value {
    json!({
        "pendingChangesAfterSave": true,
        "recoveredChangesNotWritten": true,
        "message": "The Save was written, except for recovered changes to bookmarks, page labels or the opening page: this PDF could not be read fully. EVB Viewer keeps these changes and tries them again on the next start. Do not repeat the Save.",
    })
}

/// The answer of a Save that was written while the document was edited on.
pub(super) fn saved_with_later_changes() -> Value {
    json!({
        "pendingChangesAfterSave": true,
        "message": "The Save was written. The document was changed after the Save began, and these later changes are not in the file yet.",
    })
}

/// The answer of a Save of a document its file has all of.
pub fn nothing_to_save() -> Value {
    json!({"saved": false, "reason": "There are no pending edits to save."})
}

/// `answer` with what the end of the action says over it.
pub fn completed(mut answer: Value, end: Value) -> Value {
    if let (Value::Object(answer), Value::Object(end)) = (&mut answer, end) {
        answer.extend(end);
    }
    answer
}

/// An action's answer: now, or once its job ends.
pub enum Run {
    Done(Value),
    /// The document says the same when it ends: an export, a copy, a stop.
    Wait(Wait),
    /// It changes the document, and records there what it committed.
    Change(Wait, Commit),
}

/// Where a job running on puts its answer, for the `Wait` that asks for it.
#[derive(Clone, Default)]
pub(super) struct Answer(std::sync::Arc<std::sync::Mutex<Option<Result<Value, String>>>>);

impl Answer {
    pub(super) fn send(&self, result: Result<Value, String>) {
        *self.0.lock().unwrap() = Some(result);
    }

    pub(super) fn finish_if_pending(&self, result: Result<Value, String>) {
        let mut slot = self.0.lock().unwrap();
        if slot.is_none() {
            *slot = Some(result);
        }
    }
}

/// A slot and the wait that polls it.
pub(super) fn later(timeout: Duration) -> (Answer, Wait) {
    let answer = Answer::default();
    let slot = answer.clone();
    let wait = Wait {
        poll: Box::new(move |_| slot.0.lock().unwrap().take()),
        timeout,
    };
    (answer, wait)
}

/// The answer a page operation owes an agent. Dropped unanswered, it did not complete.
pub(super) struct PageReceipt {
    answer: Answer,
    payload: Value,
    pub(super) turn: Turn,
    commit: Commit,
}

impl PageReceipt {
    pub(super) fn new(payload: Value, timeout: Duration) -> (Self, Wait, Commit) {
        let (answer, wait) = later(timeout);
        let commit = Commit::default();
        let receipt = Self {
            answer,
            payload,
            turn: Turn::default(),
            commit: commit.clone(),
        };
        (receipt, wait, commit)
    }

    pub(super) fn stale(&self, view: &Viewer, cx: &App) -> bool {
        !view.agent_current(&self.turn, cx)
    }

    /// The document took the operation as `change`.
    pub(super) fn committed(mut self, change: Committed) {
        let _ = self.commit.set(change);
        self.answer.send(Ok(self.payload.take()));
    }

    /// An extraction ended. It leaves the document alone.
    pub(super) fn extracted<T>(mut self, written: &Result<T, crate::engine::Error>) {
        let unknown = Some(crate::engine::UserReason::PublicationUncertain);
        match written {
            Ok(_) => self.answer.send(Ok(self.payload.take())),
            Err(error) if error.user_reason == unknown => self.answer.send(Err(format!(
                "Result unknown. {} Check the new file before retrying.",
                error.message
            ))),
            Err(_) => {}
        }
    }
}

impl Drop for PageReceipt {
    fn drop(&mut self) {
        self.answer.finish_if_pending(Err(
            "The page operation did not complete. Read the document again before retrying.".into(),
        ));
    }
}

/// `documentBusyAgentResult`.
fn busy() -> Value {
    json!({"ok": false, "blocked": true, "reason": "document-busy", "retryable": true})
}

/// `policy.mutatesDocument` in `useDocumentWorkspaceAgent.ts`: these are refused while a job holds
/// the document, as the toolbar refuses them.
const LOCKED: &[&str] = &[
    "ocr.start",
    "document.set_opening_page",
    "document.clear_opening_page",
    "page_labels.apply_plan",
    "page_labels.set_ranges",
    "page_labels.apply_range",
    "page_labels.set_labels",
    "page_labels.clear",
    "bookmarks.apply_plan",
    "bookmarks.set_tree",
    "bookmarks.add",
    "bookmarks.add_batch",
    "bookmarks.update",
    "bookmarks.delete",
    "bookmarks.delete_batch",
    "bookmarks.set_style",
    "annotation.update_note",
    "annotation.update_text_markup_color",
    "annotation.delete",
    "annotation.create_note",
    "annotation.create_note_at_point",
    "annotation.create_text_markup",
    "annotation.create_shape",
    "file.save_as",
    "file.repair_save",
    "file.optimize_for_interaction",
    "export.docx",
    "export.images",
    "export.multi_page_tiff",
    "page_ops.delete_selected",
    "page_ops.extract_selected",
    "page_ops.rotate_cw_selected",
    "page_ops.rotate_ccw_selected",
    "page_ops.crop",
    "page_ops.remove_crop",
    "page_ops.insert_pages",
    "page_ops.convert_to_pdf",
    "history.undo",
    "history.redo",
];

impl Viewer {
    pub(super) fn agent_current(&self, turn: &Turn, cx: &App) -> bool {
        let Some(guard) = turn.guard() else {
            return true;
        };
        let tab = self.agent_tab(cx);
        !turn.over()
            && guard.tab_id == self.tab.id
            && guard.instance == tab.instance
            && guard.content == tab.content
    }

    // Dispatch can commit an inline edit before it reaches document history.
    fn agent_history_pending(&self, cx: &App) -> bool {
        self.editor.editing() || self.is_typing_bookmark_title() || self.has_typed_value(cx)
    }

    pub fn agent_tab(&self, cx: &App) -> AgentTab {
        let shared = self.shared().map(|s| s.read(cx));
        let document = self.document.as_ref();
        let picture = shared.and_then(|s| s.clean_picture());
        let path = shared.map(|s| picture.map_or_else(|| s.destination(), |path| path.to_owned()));
        AgentTab {
            picture_source: picture.is_some(),
            file_name: Some(self.shown_title(cx)).filter(|t| !t.is_empty()),
            djvu: document.map_or_else(
                || path.as_deref().is_some_and(crate::djvu::is_djvu),
                |doc| matches!(doc.source, super::Source::Djvu(_)),
            ),
            path,
            opening: matches!(self.status, Status::Opening),
            failed: matches!(self.status, Status::Failed(_)),
            undo: shared
                .filter(|_| !self.agent_history_pending(cx))
                .and_then(|s| s.edits.as_ref()?.step_label(false)),
            dirty: self.unsaved(cx),
            saving: shared.is_some_and(|s| s.saving),
            current_page: document.map(|_| self.page as u64),
            page_count: document.map(|_| self.pages().len() as u64),
            page_labels: document.map(|d| {
                let dirty = d.edits.as_ref().is_some_and(PilotEdit::labels_dirty);
                d.labels.clone().with_dirty(dirty)
            }),
            instance: shared.map(|s| s.key),
            content: shared.map(|s| s.edits.as_ref().map_or(0, PilotEdit::content).to_string()),
            reopening: self.reopening(),
            read: document.and_then(|d| match &d.source {
                super::Source::Pdf(_) => shared.map(|s| AgentRead::Pdf {
                    path: s.view_path(),
                    revision: d.revision.to_string(),
                }),
                super::Source::Djvu(djvu) => Some(AgentRead::Djvu {
                    grant: d.grant.clone(),
                    revision: d.revision.to_string(),
                    components: djvu.components.clone(),
                }),
            }),
        }
    }

    /// Shows a one-based page only when the reader is visible and the page exists.
    pub fn agent_go_to_page(&mut self, page: u64, cx: &mut Context<Self>) -> bool {
        let count = self.pages().len() as u64;
        if self.scan_open() || self.document.is_none() || page == 0 || page > count {
            return false;
        }
        self.explicit_jump(page as usize, cx);
        cx.notify();
        true
    }

    /// What the Assistant took out of the document since the last Save (`SharedDocument::agent_removals`).
    pub fn agent_removals(&self, cx: &App) -> Vec<(u64, u32)> {
        self.shared()
            .map(|shared| shared.read(cx).agent_removals())
            .unwrap_or_default()
    }

    /// Whether `command` would write the file without its protection and the user has not agreed to that.
    pub fn saves_unprotected(
        &self,
        command: &crate::assistant::workspace::Command,
        cx: &App,
    ) -> bool {
        use crate::assistant::workspace::Command;
        // A clean Save writes nothing. A repair always writes.
        let writes = !matches!(command, Command::Save { .. }) || self.unsaved(cx);
        // A Yes to an unprotected copy is none to writing over the protected file.
        writes
            && self
                .shared()
                .is_some_and(|shared| shared.read(cx).asks_before_save(false, cx))
    }

    /// The Save command, as the toolbar runs it, and the wait for how it ends.
    pub fn agent_save(&mut self, turn: &Turn, window: &mut Window, cx: &mut Context<Self>) -> Wait {
        let (mut receipt, wait) = super::editor::SaveReceipt::new(
            "The Save did not complete; re-read the document before reporting it saved.",
        );
        receipt.turn = turn.clone();
        if receipt.stale(self, cx) {
            return wait;
        }
        self.commit_inline_editors(window, cx);
        receipt.prepared(self, cx);
        if receipt.stale(self, cx) {
            return wait;
        }
        self.keep_note_open_then(window, cx, move |viewer, _, cx| {
            receipt.prepared(viewer, cx);
            if !receipt.stale(viewer, cx) {
                viewer.save_with_receipt(Some(receipt), cx);
            }
        });
        wait
    }

    /// Subscribes to the document's shared search index at the revision this view shows.
    pub fn agent_search(
        viewer: &gpui::Entity<Self>,
        cx: &mut App,
    ) -> Result<
        (
            crate::search::Search,
            futures::channel::mpsc::UnboundedReceiver<crate::search::Event>,
        ),
        String,
    > {
        let (source, revision, shared) = {
            let view = viewer.read(cx);
            let doc = view
                .document
                .as_ref()
                .ok_or_else(|| format!("Tab {} does not have an open document.", view.tab.id))?;
            (
                doc.search_source(),
                doc.revision.to_string(),
                view.shared().cloned(),
            )
        };
        let sub = if let Some(shared) = shared {
            shared.update(cx, |shared, _| shared.search.subscribe(source, &revision))
        } else {
            crate::search::Search::start(source, &revision)
        };
        sub.map_err(|e| e.message)
    }

    /// The tab is shown in its pane and its document is open, for the actions that need its view.
    fn agent_ready(&self) -> Result<(), String> {
        match self.status {
            Status::Opening => Err(format!(
                "Workspace for tab {} is not attached yet.",
                self.tab.id
            )),
            _ if self.document.is_none() => Err(format!(
                "Tab {} does not have an open document.",
                self.tab.id
            )),
            _ => Ok(()),
        }
    }

    /// A job holds the document: OCR, a page operation, a conversion, a note being saved.
    fn agent_locked(&self, cx: &App) -> bool {
        self.editor.busy()
            || self.converting()
            || self
                .shared()
                .is_some_and(|s| s.read(cx).paging() || s.read(cx).ocr.active())
    }

    /// What `action` would act on, when the command interpreter would run it for this view.
    fn agent_enabled(
        &self,
        action: Action,
        window: &Window,
        cx: &App,
    ) -> Result<Option<u64>, String> {
        let state = action.state(self.focus_state(window, cx));
        if !state.enabled || !crate::application::update::accepting(cx) {
            return Err(format!(
                "The {} command is not available for tab {} now.",
                action.descriptor().0,
                self.tab.id
            ));
        }
        Ok(state.target)
    }

    /// Runs `action` as the command interpreter would, when it is enabled for this view.
    fn agent_dispatch(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let target = self.agent_enabled(action, window, cx)?;
        self.dispatch(action, Origin::Agent, target, window, cx);
        Ok(())
    }

    fn agent_zoom(&self) -> f64 {
        let scale = if self.scan_open() {
            self.scan_scale()
        } else {
            self.scale(self.viewport)
        };
        (scale * 1e4).round() / 1e4
    }

    #[cfg(test)]
    pub fn agent_action(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        self.agent_action_for_turn(id, input, dry_run, &Default::default(), window, cx)
    }

    /// One capability of this view (`runAgentAction`): parse, refuse while a job holds the document,
    /// stop at a dry run, then run it through the command a user would.
    pub fn agent_action_for_turn(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        turn: &Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        self.agent_ready()?;
        self.agent_parse(id, input, dry_run, cx)?;
        if LOCKED.contains(&id) && self.agent_locked(cx) {
            return Ok(Run::Done(busy()));
        }
        if matches!(id, "history.undo" | "history.redo") && self.agent_history_pending(cx) {
            return Err("Finish or cancel the open edit before using Undo or Redo.".into());
        }
        let rotation = match id {
            "page_ops.rotate_cw_selected" | "page_ops.rotate_ccw_selected" => {
                let clockwise = id == "page_ops.rotate_cw_selected";
                let plan =
                    rotation::Rotation::plan(input, clockwise, self.pages().len() as u32, || {
                        self.selected_page_targets().pages
                    })?;
                Some((clockwise, plan, self.shown_generation()))
            }
            _ => None,
        };
        if dry_run {
            if id == "bookmarks.set_style" {
                self.agent_bookmarks(id, input, true, cx)?;
            }
            let mut reply = rotation
                .as_ref()
                .map_or_else(|| json!({}), |(_, plan, _)| plan.reply());
            reply["dryRun"] = true.into();
            reply["wouldRun"] = true.into();
            return Ok(Run::Done(reply));
        }
        if LOCKED.contains(&id)
            && !matches!(id, "file.save_as" | "file.repair_save")
            && !self.finish_image(true, cx)
        {
            return Err("The picture being placed could not be applied.".into());
        }
        if let Some((clockwise, plan, generation)) = rotation {
            return self.agent_rotate(clockwise, plan, generation, turn, window, cx);
        }
        let done = |value: Value| Ok(Run::Done(value));
        match id {
            "ui.open_sidebar_tab" => done(self.agent_sidebar_tab(input, window, cx)?),
            "ui.toggle_sidebar" => {
                self.agent_dispatch(Action::Reader(Reader::ToggleSidebar), window, cx)?;
                done(json!({"showSidebar": self.agent_sidebar_open()}))
            }
            "ui.close_popups" => {
                self.dismiss(window, cx);
                self.cancel_capture(cx);
                cx.notify();
                done(json!({}))
            }
            "view.zoom_in" | "view.zoom_out" | "view.actual_size" => {
                let action = match id {
                    "view.zoom_in" => Action::Reader(Reader::Zoom),
                    "view.zoom_out" => Action::ZoomOut,
                    _ => Action::Reader(Reader::ActualSize),
                };
                self.agent_dispatch(action, window, cx)?;
                done(json!({"zoom": self.agent_zoom()}))
            }
            "view.fit_width" | "view.fit_height" => {
                let width = id == "view.fit_width";
                let action = Action::Reader(if width {
                    Reader::FitWidth
                } else {
                    Reader::FitHeight
                });
                self.agent_dispatch(action, window, cx)?;
                let mode = match self.zoom {
                    Zoom::FitWidth => Value::from("width"),
                    Zoom::FitHeight => Value::from("height"),
                    Zoom::Manual(_) => Value::Null,
                };
                done(json!({"fitMode": mode}))
            }
            "view.toggle_continuous_scroll" => {
                self.agent_dispatch(Action::Reader(Reader::ContinuousScroll), window, cx)?;
                done(json!({"continuousScroll": self.continuous}))
            }
            "view.set_mode" => {
                let mode = input
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(crate::layout::ViewMode::from_json_str)
                    .unwrap_or_default();
                let focus = self.focus_state(window, cx);
                if !Action::Reader(Reader::ViewMode).state(focus).enabled {
                    return Err(format!(
                        "The view-mode command is not available for tab {} now.",
                        self.tab.id
                    ));
                }
                self.set_view_mode(mode);
                cx.notify();
                done(json!({"viewMode": self.view_mode.as_str()}))
            }
            "history.undo" | "history.redo" => {
                // Another step or page operation is not this one's change.
                if self.shared().is_some_and(|s| s.read(cx).paging()) {
                    return done(busy());
                }
                let redo = id == "history.redo";
                let edits = self.document.as_ref().and_then(|d| d.edits.as_ref());
                let name = if redo { "Redo" } else { "Undo" };
                let before = edits
                    .filter(|e| if redo { e.can_redo() } else { e.can_undo() })
                    .ok_or_else(|| format!("{name} is not currently available."))?
                    .content();
                let read = self.shared().map_or(0, |shared| shared.read(cx).generation);
                let action = Action::Reader(if redo { Reader::Redo } else { Reader::Undo });
                let target = self.agent_enabled(action, window, cx)?;
                self.dispatch_for(
                    action,
                    (Origin::Agent, None, Some(turn.clone())),
                    target,
                    None,
                    window,
                    cx,
                );
                let answer = move |view: &Self, cx: &App| {
                    let edits = view.shared().and_then(|s| s.read(cx).edits.as_ref());
                    // After exactly one replay the opposite cursor names the command just crossed.
                    let step = edits
                        .filter(|e| e.content() == before + 1)
                        .and_then(|e| e.step_label(!redo))
                        .ok_or_else(|| {
                            format!("Could not confirm the {name} step. Re-read the document.")
                        })?;
                    Ok(json!({
                        "step": step,
                        "canUndo": edits.is_some_and(PilotEdit::can_undo),
                        "canRedo": edits.is_some_and(PilotEdit::can_redo),
                        "canSave": edits.is_some_and(PilotEdit::dirty),
                    }))
                };
                let Some(shared) = self.shared().cloned() else {
                    return done(answer(self, cx)?);
                };
                if !shared.read(cx).paging() {
                    let answer = answer(self, cx)?;
                    shared.update(cx, |document, cx| document.changed_by_agent(read, cx));
                    return done(answer);
                }
                // The step changes the bytes: a worker does it, and the document records whose it is
                // where it lands.
                let commit = shared
                    .read(cx)
                    .agent_step()
                    .ok_or_else(|| format!("{name} did not start a history step."))?;
                let receipt = commit.clone();
                let viewer = cx.entity();
                Ok(Run::Change(
                    Wait {
                        poll: Box::new(move |cx| {
                            let view = viewer.read(cx);
                            if view.shared().is_some_and(|s| s.read(cx).paging()) {
                                return None;
                            }
                            if receipt
                                .get()
                                .is_none_or(|c| c.before != before || c.after != before + 1)
                            {
                                return Some(Err(format!(
                                    "{name} did not confirm a history step."
                                )));
                            }
                            Some(answer(view, cx))
                        }),
                        timeout: crate::assistant::limits::PAGE_OP_TIMEOUT,
                    },
                    commit,
                ))
            }
            id if id.starts_with("bookmarks.") || id == "toc.read" => {
                done(self.agent_bookmarks(id, input, false, cx)?)
            }
            "page_labels.read" | "page_labels.preview" => done(self.agent_labels(id, input, cx)?),
            id if id.starts_with("page_labels.") => done(self.agent_label_write(id, input, cx)?),
            "document.read_opening_page"
            | "document.set_opening_page"
            | "document.clear_opening_page" => done(self.agent_opening(id, input, cx)?),
            id if id.starts_with("annotation.") => {
                self.agent_annotation(id, input, turn, window, cx)
            }
            _ => self.agent_job(id, input, turn, window, cx),
        }
    }

    /// The parse step of each handler, which runs before a dry run returns.
    fn agent_parse(
        &self,
        id: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        cx: &App,
    ) -> Result<(), String> {
        let total = self.pages().len() as u32;
        match id {
            "ui.open_sidebar_tab" => {
                let tab = ["tab", "sidebarTab"]
                    .iter()
                    .find_map(|k| input.get(*k).and_then(Value::as_str).map(str::trim));
                if !matches!(
                    tab,
                    Some("annotations" | "bookmarks" | "thumbnails" | "search" | "text")
                ) {
                    return Err("ui.open_sidebar_tab requires input.tab: annotations, bookmarks, thumbnails, search, or text.".into());
                }
            }
            "view.set_mode" => {
                if !matches!(
                    input.get("mode").and_then(Value::as_str).map(str::trim),
                    Some("single" | "facing" | "facing-first-single")
                ) {
                    return Err("view.set_mode requires input.mode: single, facing, or facing-first-single.".into());
                }
            }
            "annotation.select_tool" => {
                const TOOLS: [&str; 14] = [
                    "none",
                    "select",
                    "highlight",
                    "underline",
                    "strikethrough",
                    "squiggly",
                    "text",
                    "note",
                    "draw",
                    "rectangle",
                    "circle",
                    "line",
                    "arrow",
                    "stamp",
                ];
                if !input
                    .get("tool")
                    .and_then(Value::as_str)
                    .is_some_and(|t| TOOLS.contains(&t))
                {
                    return Err("annotation.select_tool requires input.tool to be a supported annotation tool.".into());
                }
            }
            "document.set_opening_page" => {
                metadata::opening_input(input, id, total)?;
            }
            "page_labels.apply_plan" if dry_run => {
                self.agent_labels("page_labels.preview", input, cx)?;
            }
            id if id.starts_with("page_labels.") => {
                crate::page_labels::plan::parse(id, input, total)?;
            }
            id if id.starts_with("bookmarks.") => {
                crate::assistant::mcp::bookmarks::parse(id, input)?;
            }
            id if id.starts_with("annotation.") => annotations::parse(id, input)?,
            _ => jobs::parse(self, id, input, cx)?,
        }
        Ok(())
    }

    fn agent_sidebar_open(&self) -> bool {
        self.sides.sidebar_open()
    }

    fn agent_sidebar_name(&self) -> &'static str {
        match self.sidebar_panel() {
            super::tab::Panel::Annotations => "annotations",
            super::tab::Panel::Bookmarks => "bookmarks",
            super::tab::Panel::Search => "search",
            _ => "thumbnails",
        }
    }

    fn agent_sidebar_tab(
        &mut self,
        input: &Map<String, Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        use super::tab::Panel;
        let tab = ["tab", "sidebarTab"]
            .iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str))
            .unwrap_or_default()
            .trim();
        if tab == "text" {
            if !self.review_open() {
                self.agent_dispatch(Action::Reader(Reader::ToggleTextReview), window, cx)?;
            }
            return Ok(json!({"showSidebar": self.agent_sidebar_open(),
                "sidebarTab": self.agent_sidebar_name(), "showTextReview": true}));
        }
        if tab == "search" {
            self.agent_dispatch(Action::Find, window, cx)?;
            return Ok(json!({"showSidebar": self.agent_sidebar_open(), "sidebarTab": "search"}));
        } else {
            if !self.agent_sidebar_open() {
                self.agent_dispatch(Action::Reader(Reader::ToggleSidebar), window, cx)?;
            }
            let panel = match tab {
                "annotations" => Panel::Annotations,
                "bookmarks" => Panel::Bookmarks,
                _ => Panel::Pages,
            };
            self.show_sidebar_panel(panel, window, cx);
        }
        Ok(
            json!({"showSidebar": self.agent_sidebar_open(), "sidebarTab": self.agent_sidebar_name()}),
        )
    }
}
