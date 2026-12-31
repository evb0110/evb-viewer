//! Annotations (`createDocumentAgentAnnotations.ts` and its note actions): the live annotations of the
//! shared history as stable-keyed summaries, and their edits through the same history calls the
//! annotation tools make, each one undoable command of the shared document.
use super::{
    super::marked_words::{AllWords, Passage},
    Run, Viewer, later,
};
use crate::{
    history::annotations::{Entity, Kind},
    jobs::Stop,
    pilot_edit::{Commit, Committed, NoteDraft, PilotEdit, geometry, kinds},
    shell::commands::Action,
};
use gpui::{Context, Window};
use serde_json::{Map, Value, json};
use std::time::Duration;

fn string<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn number(input: &Map<String, Value>, key: &str) -> Option<f64> {
    input.get(key)?.as_f64().filter(|n| n.is_finite())
}

const MARKUPS: [&str; 4] = ["highlight", "underline", "strikethrough", "squiggly"];
const SHAPES: [&str; 5] = ["draw", "rectangle", "circle", "line", "arrow"];

/// The parse steps of the annotation handlers.
pub(super) fn parse(id: &str, input: &Map<String, Value>) -> Result<(), String> {
    match id {
        "annotation.create_text_markup" => {
            if ["text", "query", "selectionText"]
                .iter()
                .all(|k| string(input, k).is_none())
            {
                return Err("annotation.create_text_markup requires input.text.".into());
            }
            let markup = ["markup", "tool", "kind"]
                .iter()
                .find_map(|k| string(input, k));
            if !MARKUPS.contains(&markup.unwrap_or("highlight")) {
                return Err("annotation.create_text_markup requires input.markup: highlight, underline, strikethrough, or squiggly.".into());
            }
        }
        "annotation.create_note_at_point" => {
            let x = number(input, "pageX").or_else(|| number(input, "x"));
            let y = number(input, "pageY").or_else(|| number(input, "y"));
            if x.is_none() || y.is_none() {
                return Err(
                    "annotation.create_note_at_point requires input.pageX and input.pageY.".into(),
                );
            }
        }
        "annotation.create_shape" => {
            let shape = ["shape", "tool", "kind"]
                .iter()
                .find_map(|k| string(input, k));
            if !shape.is_some_and(|s| SHAPES.contains(&s)) {
                return Err("annotation.create_shape requires input.shape: draw, rectangle, circle, line, or arrow.".into());
            }
            if start(input).is_none() {
                return Err(
                    "annotation.create_shape requires normalized input.x and input.y coordinates."
                        .into(),
                );
            }
        }
        "annotation.update_note" => {
            if ["text", "note", "noteText"]
                .iter()
                .all(|k| input.get(*k).and_then(Value::as_str).is_none())
            {
                return Err("annotation.update_note requires input.text.".into());
            }
        }
        "annotation.update_text_markup_color" if string(input, "color").is_none() => {
            return Err("annotation.update_text_markup_color requires input.color.".into());
        }
        _ => {}
    }
    Ok(())
}

fn point(value: &Value) -> Option<[f64; 2]> {
    let point = value.as_object()?;
    let x = number(point, "x").or_else(|| number(point, "pageX"))?;
    let y = number(point, "y").or_else(|| number(point, "pageY"))?;
    Some([x, y])
}

fn points(value: Option<&Value>) -> Vec<[f64; 2]> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(point)
        .collect()
}

fn strokes(input: &Map<String, Value>) -> Vec<Vec<[f64; 2]>> {
    input
        .get("strokes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|stroke| points(Some(stroke)))
        .filter(|stroke| !stroke.is_empty())
        .collect()
}

/// The shape's first point: `x`/`y`, else the first point or stroke point.
fn start(input: &Map<String, Value>) -> Option<[f64; 2]> {
    let first = points(input.get("points"))
        .first()
        .copied()
        .or_else(|| strokes(input).first().and_then(|s| s.first().copied()));
    let x = number(input, "x")
        .or_else(|| number(input, "pageX"))
        .or(first.map(|p| p[0]))?;
    let y = number(input, "y")
        .or_else(|| number(input, "pageY"))
        .or(first.map(|p| p[1]))?;
    Some([x, y])
}

/// The PDF subtype a reader of the file would see.
fn subtype(entity: &Entity) -> &str {
    let field = |key: &str| entity.fields.get(key).and_then(Value::as_str);
    match entity.kind {
        Kind::TextMarkup => field("subtype").unwrap_or("Highlight"),
        Kind::Note => "Text",
        Kind::TextBox => "FreeText",
        Kind::PlacedImage => "Stamp",
        Kind::Shape => match field("tool") {
            Some("rectangle") => "Square",
            Some("circle") => "Circle",
            Some("line" | "arrow") => "Line",
            Some("polygon") => "Polygon",
            _ => "Ink",
        },
    }
}

fn text_of(entity: &Entity) -> &str {
    let key = if entity.kind == Kind::TextBox {
        "text"
    } else {
        "contents"
    };
    entity
        .fields
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// How long a list reads the words of marks on pages that are not on the screen.
const WORDS_LIMIT: Duration = Duration::from_secs(20);

/// Stops the reading of marked words when the wait for them is dropped.
struct Waiting(Stop);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Puts the words of one mark into its summary, and says whether they are all there.
fn add_words(comment: &mut Value, words: Option<&Passage>) {
    comment["previewText"] = words.map(|words| words.text.as_str()).into();
    comment["previewTextComplete"] = words.is_some_and(|words| words.complete).into();
}

const FILE_CHANGED: &str = "The file changed while the marked text was being read, so the words read from it were dropped. Open the file again.";

/// Puts the marked words into the summaries of `reply[key]`, and says whether every mark has all of
/// its words.
fn add_marked_words(reply: &mut Value, key: &str, marks: usize, words: &AllWords) {
    let mut complete = 0;
    for item in reply[key].as_array_mut().into_iter().flatten() {
        let id = item["id"].as_str().unwrap_or_default();
        if let Some(Some(text)) = words.found.get(id) {
            add_words(item, Some(text));
            complete += usize::from(text.complete);
        }
    }
    reply["previewTextComplete"] = (complete == marks).into();
    reply["previewTextError"] = words.file_changed.then_some(FILE_CHANGED).into();
}

/// `normalizeAgentAnnotationComment`. The marked words are the caller's to add.
fn stable_key(entity: &Entity, bytes: u64) -> String {
    let location = entity.identity.pdf_ref.as_deref().unwrap_or_else(|| {
        if crate::pilot_edit::locked(entity) {
            "inline"
        } else {
            "editor"
        }
    });
    format!(
        "evb:{bytes}:{location}:{}:{}",
        entity.page_index, entity.identity.id
    )
}

fn summary(entity: &Entity, bytes: u64) -> Value {
    let field = |key: &str| entity.fields.get(key).cloned().unwrap_or(Value::Null);
    let id = &entity.identity.id;
    let marker = kinds::bounds(entity)
        .map(|b| json!({"left": b.left, "top": b.top, "width": b.width, "height": b.height}));
    let color = if entity.kind == Kind::Shape {
        field("strokeColor")
    } else {
        field("color")
    };
    json!({
        "id": id, "stableKey": stable_key(entity, bytes), "annotationId": id, "uid": entity.identity.pdf_ref,
        "pageIndex": entity.page_index, "pageNumber": entity.page_index + 1,
        "text": text_of(entity), "displayText": null, "previewText": null,
        "previewTextComplete": (entity.kind == Kind::TextMarkup).then_some(false), "kindLabel": null,
        "subtype": subtype(entity), "author": entity.author, "createdAt": null,
        "modifiedAt": entity.fields.get("modified").cloned().unwrap_or(Value::Null),
        "color": color, "fillColor": field("fill"), "opacity": field("opacity"),
        "strokeWidth": field("strokeWidth"),
        "readOnly": crate::pilot_edit::locked(entity),
        "source": if entity.identity.pdf_ref.is_some() || crate::pilot_edit::locked(entity) { "pdf" } else { "editor" },
        "hasNote": entity.kind == Kind::Note || !text_of(entity).trim().is_empty(),
        "markerRect": marker,
    })
}

fn note_eligible(entity: &Entity) -> bool {
    matches!(entity.kind, Kind::Note | Kind::TextMarkup)
}

impl Viewer {
    fn admit_note_update(&self, id: &str, cx: &gpui::App) -> Result<(), String> {
        if self
            .shared()
            .is_some_and(|doc| doc.read(cx).note_pending(id))
        {
            return Err("Finish editing this note before updating it.".into());
        }
        Ok(())
    }

    fn agent_edits(&self) -> Result<&PilotEdit, String> {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .ok_or_else(|| {
                format!(
                    "Tab {} does not have an editable document yet.",
                    self.tab.id
                )
            })
    }

    /// `findAgentAnnotationComment`.
    fn agent_find(&self, input: &Map<String, Value>) -> Result<Entity, String> {
        let edits = self.agent_edits()?;
        let matches_alias = |entity: &Entity, key: &str| {
            entity.identity.id == key || entity.identity.pdf_ref.as_deref() == Some(key)
        };
        let typed = string(input, "stableKey").filter(|key| key.starts_with("evb:"));
        let mut found: Option<&Entity> = None;
        for field in ["stableKey", "annotationId", "id"] {
            let Some(key) = string(input, field) else {
                continue;
            };
            // A current typed key establishes identity. Further selectors only
            // confirm it, even when a rewrite has made raw aliases unsafe alone.
            if let (Some(_), Some(entity)) = (typed, found) {
                if !matches_alias(entity, key) {
                    return Err("Ambiguous annotation. Use the current stable key.".into());
                }
                continue;
            }
            let mut candidates = edits.live().filter(|entity| {
                if typed.is_some() {
                    return key == stable_key(entity, edits.bytes());
                }
                // A page rewrite can reassign both /NM and object numbers.
                // Only keys from the current read may select a PDF row then.
                (edits.bytes() == 0
                    || (entity.identity.pdf_ref.is_none() && !crate::pilot_edit::locked(entity)))
                    && matches_alias(entity, key)
            });
            let candidate = candidates
                .next()
                .ok_or("Annotation is no longer here. List annotations again.")?;
            if candidates.next().is_some()
                || found.is_some_and(|other| other.identity.id != candidate.identity.id)
            {
                return Err("Ambiguous annotation. Use the current stable key.".into());
            }
            found = Some(candidate);
        }
        found
            .cloned()
            .ok_or_else(|| "List annotations and supply a stable key.".into())
    }

    fn agent_tool_name(&self) -> &'static str {
        use super::super::{editor::Tool, figures::Figure};
        match self.editor.tool {
            None => "none",
            Some(Tool::Note) => "note",
            Some(Tool::Highlight) => "highlight",
            Some(Tool::Underline) => "underline",
            Some(Tool::StrikeOut) => "strikethrough",
            Some(Tool::Squiggly) => "squiggly",
            Some(Tool::Text) => "text",
            Some(Tool::Draw) => "draw",
            Some(Tool::Shape(Figure::Rectangle)) => "rectangle",
            Some(Tool::Shape(Figure::Circle)) => "circle",
            Some(Tool::Shape(Figure::Line)) => "line",
            Some(Tool::Shape(Figure::Arrow)) => "arrow",
        }
    }

    /// Commits `change` of the history as one edit, as the annotation tools do.
    fn agent_edit<T>(
        &mut self,
        event: &'static str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut PilotEdit) -> Result<T, crate::engine::Error>,
    ) -> Result<T, String> {
        let (_, mut edits) = self.edit_snapshot().ok_or_else(|| {
            format!(
                "Tab {} does not have an editable document yet.",
                self.tab.id
            )
        })?;
        let value = change(&mut edits).map_err(|error| error.message)?;
        if !self.commit_edits(edits, cx) {
            return Err(if crate::application::update::sealed(cx) {
                "EVB Viewer is restarting to install an update. Nothing was changed.".into()
            } else {
                "The edit could not be applied right now.".into()
            });
        }
        self.record(json!({"event": event, "source": "agent"}));
        cx.notify();
        Ok(value)
    }

    fn agent_summary(&self, id: &str) -> Value {
        self.agent_edits()
            .ok()
            .and_then(|edits| edits.get(id))
            .map_or(Value::Null, |entity| self.agent_comment(entity))
    }

    /// The summary of one annotation, with its marked words if they are already read.
    fn agent_comment(&self, entity: &Entity) -> Value {
        let mut comment = summary(entity, self.agent_edits().map_or(0, PilotEdit::bytes));
        if entity.kind == Kind::TextMarkup {
            let words = self.word_of(entity);
            add_words(&mut comment, words.as_ref());
        }
        comment
    }

    /// Answers with a list of summaries once the words of its marks are read. Marks on pages that
    /// cannot be read in time keep no words, and the answer says so.
    fn agent_list(&self, mut reply: Value, key: &'static str, cx: &mut Context<Self>) -> Run {
        let items = reply[key].as_array().into_iter().flatten();
        let ids = items.filter_map(|item| item["id"].as_str());
        let mut words = self.words_of(&ids.collect());
        let marks = words.marks();
        let Some(document) = self.document.as_ref().filter(|_| words.pages_to_read() > 0) else {
            add_marked_words(&mut reply, key, marks, &words);
            return Run::Done(reply);
        };
        let (grant, revision) = (document.grant.clone(), document.revision.to_string());
        let (answer, mut wait) = later(Duration::from_secs(60));
        let stop = Stop::default();
        // The reading also ends when nobody waits for the answer any more.
        let waiting = Waiting(stop.clone());
        let mut poll = wait.poll;
        wait.poll = Box::new(move |cx| {
            let _held = &waiting;
            poll(cx)
        });
        let (executor, late) = (cx.background_executor().clone(), stop.clone());
        let limit = executor.timer(WORDS_LIMIT);
        executor
            .spawn(async move {
                limit.await;
                late.stop();
            })
            .detach();
        executor
            .spawn(async move {
                words.read(grant, revision, &stop, &|_| {});
                add_marked_words(&mut reply, key, marks, &words);
                answer.send(Ok(reply));
            })
            .detach();
        Run::Wait(wait)
    }

    fn agent_inventory(&self, uri: Value, key: &str, items: Vec<Value>, cx: &gpui::App) -> Value {
        let total = self.pages().len();
        let ready = self.agent_edits().is_ok_and(PilotEdit::ready);
        let inventory = self.shared().and_then(|doc| doc.read(cx).inventory());
        let mut out = Map::new();
        out.insert("uri".into(), uri);
        out.insert("tabId".into(), self.tab.id.clone().into());
        out.insert(
            "status".into(),
            if ready {
                "ready"
            } else if inventory.is_some() {
                "error"
            } else {
                "loading"
            }
            .into(),
        );
        out.insert("count".into(), items.len().into());
        out.insert(
            "inventoryComplete".into(),
            inventory.map_or(ready, |i| i.complete).into(),
        );
        out.insert(
            "inventoryOmissions".into(),
            inventory
                .into_iter()
                .flat_map(|i| &i.omissions)
                .map(|o| Value::from(o.as_str()))
                .collect(),
        );
        out.insert(
            "inventoryScannedPageCount".into(),
            inventory
                .map_or(if ready { total } else { 0 }, |i| i.scanned_page_count)
                .into(),
        );
        out.insert(
            "inventoryTotalPageCount".into(),
            inventory.map_or(total, |i| i.total_page_count).into(),
        );
        out.insert(
            "inventoryFailedPageCount".into(),
            inventory.map_or(0, |i| i.unreadable_pages.len()).into(),
        );
        out.insert(key.into(), items.into());
        Value::Object(out)
    }

    pub(super) fn agent_annotation(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        turn: &crate::assistant::scope::Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        let done = |value: Value| Ok(Run::Done(value));
        let uri = |kind: &str| {
            input
                .get("uri")
                .cloned()
                .unwrap_or_else(|| format!("evb://document/{}/{kind}", self.tab.id).into())
        };
        match id {
            "annotation.list" => {
                let edits = self.agent_edits()?;
                let items = edits.live().map(|e| summary(e, edits.bytes())).collect();
                let reply = self.agent_inventory(uri("annotations"), "annotations", items, cx);
                Ok(self.agent_list(reply, "annotations", cx))
            }
            "annotation.list_notes" => {
                let open: Vec<_> = self.editor.snapshots(cx).collect();
                let edits = self.agent_edits()?;
                let notes = edits
                    .live()
                    .chain(
                        open.iter()
                            .filter(|d| edits.get(d.id()).is_none())
                            .map(NoteDraft::annotation),
                    )
                    .filter(|e| note_eligible(e))
                    .filter(|e| {
                        e.kind == Kind::Note
                            || !text_of(e).trim().is_empty()
                            || open.iter().any(|d| d.id() == e.identity.id)
                    })
                    .map(|e| {
                        let draft = open.iter().find(|d| d.id() == e.identity.id);
                        let mut note = summary(e, edits.bytes());
                        if let Some(draft) = draft {
                            note["text"] = draft.text.clone().into();
                        }
                        note["isOpen"] = draft.is_some().into();
                        note["isMinimized"] = false.into();
                        note["saving"] = (draft.is_some() && self.editor.busy()).into();
                        note["error"] = Value::Null;
                        note["saveMode"] = if crate::pilot_edit::locked(e) {
                            Value::Null
                        } else {
                            "auto".into()
                        };
                        note
                    })
                    .collect();
                let reply = self.agent_inventory(uri("notes"), "notes", notes, cx);
                Ok(self.agent_list(reply, "notes", cx))
            }
            "annotation.focus" => {
                let entity = self.agent_find(input)?;
                self.focus_note(&entity.identity.id, window, cx);
                done(json!({"comment": self.agent_comment(&entity)}))
            }
            "annotation.open_note" => {
                let entity = self.agent_find(input)?;
                if !note_eligible(&entity) || NoteDraft::editing(&entity).is_none() {
                    return Err("This annotation does not support a separate note.".into());
                }
                self.editor.select(Some(entity.identity.id.clone()));
                if !self.edit_selected(window, cx) {
                    return Err(format!(
                        "The note of tab {} cannot be opened now.",
                        self.tab.id
                    ));
                }
                done(json!({"comment": self.agent_comment(&entity)}))
            }
            "annotation.update_note" => {
                let entity = self.agent_find(input)?;
                if crate::pilot_edit::locked(&entity) {
                    return Err("This annotation is read-only.".into());
                }
                if input.get("markerRect").is_some_and(|m| !m.is_null()) {
                    return Err("annotation.update_note cannot move a note marker in this EVB Viewer build.".into());
                }
                let text = ["text", "note", "noteText"]
                    .iter()
                    .find_map(|k| input.get(*k).and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_owned();
                let Some(mut draft) = NoteDraft::editing(&entity) else {
                    return Err("This annotation does not support a separate note.".into());
                };
                draft.text = text;
                let id = entity.identity.id.clone();
                self.admit_note_update(&id, cx)?;
                if draft.sticky_note() {
                    self.agent_edit("annotation-note-updated", cx, |edits| {
                        edits.accept_sticky(draft)
                    })?;
                    self.follow_note_draft(None, cx);
                    return done(json!({"updated": true, "comment": self.agent_summary(&id)}));
                }
                // A label's text needs its appearance shaped first, off the interface thread.
                let page = self
                    .document
                    .as_ref()
                    .and_then(|doc| doc.pages.get(draft.page() - 1).copied())
                    .ok_or("The annotation's page is not in the document.")?;
                let shape = self.agent_edits()?.prepare_note(draft, page);
                let (answer, wait) = later(Duration::from_secs(60));
                let commit = Commit::default();
                let committed = commit.clone();
                let turn = turn.clone();
                let task = cx.background_executor().spawn(async move { shape() });
                cx.spawn(async move |this, cx| {
                    let prepared = task.await;
                    let result = this
                        .update(cx, |viewer, cx| {
                            let prepared = prepared.map_err(|e| e.message)?;
                            if !viewer.agent_current(&turn, cx) {
                                return Err(
                                    "The turn or document changed. Read the text box again.".into(),
                                );
                            }
                            viewer.admit_note_update(&id, cx)?;
                            let change =
                                viewer.agent_edit("annotation-note-updated", cx, |edits| {
                                    let before = edits.content();
                                    edits.accept_agent_note(prepared, &entity, &turn)?;
                                    Ok(Committed {
                                        before,
                                        after: edits.content(),
                                    })
                                })?;
                            let _ = committed.set(change);
                            Ok(json!({"updated": true, "comment": viewer.agent_summary(&id)}))
                        })
                        .unwrap_or_else(|_| {
                            Err("The tab closed before the note was updated.".into())
                        });
                    answer.send(result);
                })
                .detach();
                Ok(Run::Change(wait, commit))
            }
            "annotation.update_text_markup_color" => {
                let entity = self.agent_find(input)?;
                let color =
                    string(input, "color").and_then(crate::shell::settings::normalize_hex_rgb_opt);
                let (Kind::TextMarkup, Some(color)) = (entity.kind, color) else {
                    return Err("Text markup annotation color could not be updated.".into());
                };
                let id = entity.identity.id.clone();
                self.agent_edit("annotation-recolored", cx, |edits| {
                    edits.recolor(&id, &color)
                })?;
                let mut comment = self.agent_summary(&id);
                comment["colorEdited"] = true.into();
                done(json!({"updated": true, "comment": comment}))
            }
            "annotation.delete" => {
                let entity = self.agent_find(input)?;
                let id = entity.identity.id.clone();
                let key = stable_key(&entity, self.agent_edits()?.bytes());
                self.agent_edit("annotation-deleted", cx, |edits| edits.remove(&id))?;
                if self.editor.selected() == Some(id.as_str()) {
                    self.editor.select(None);
                }
                done(json!({"deletedStableKey": key}))
            }
            "annotation.create_note" => {
                if self.agent_tool_name() != "note"
                    && self
                        .agent_dispatch(
                            Action::Reader(crate::shell::catalog::Command::QuickNote),
                            window,
                            cx,
                        )
                        .is_err()
                {
                    return done(json!({"ok": false, "annotationTool": self.agent_tool_name()}));
                }
                done(json!({"annotationTool": self.agent_tool_name()}))
            }
            "annotation.select_tool" => {
                use super::super::{editor::Tool, figures::Figure};
                let tool = match input
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "none" | "select" => None,
                    "note" => Some(Tool::Note),
                    "highlight" => Some(Tool::Highlight),
                    "underline" => Some(Tool::Underline),
                    "strikethrough" => Some(Tool::StrikeOut),
                    "squiggly" => Some(Tool::Squiggly),
                    "text" => Some(Tool::Text),
                    "draw" => Some(Tool::Draw),
                    "rectangle" => Some(Tool::Shape(Figure::Rectangle)),
                    "circle" => Some(Tool::Shape(Figure::Circle)),
                    "line" => Some(Tool::Shape(Figure::Line)),
                    "arrow" => Some(Tool::Shape(Figure::Arrow)),
                    _ => {
                        return done(
                            json!({"ok": false, "annotationTool": self.agent_tool_name()}),
                        );
                    }
                };
                match tool {
                    None => {
                        if self.editor.tool.is_some() || self.area.is_some() {
                            self.end_tool();
                            cx.notify();
                        }
                    }
                    Some(tool) if self.editor.tool != Some(tool) => {
                        if self.agent_dispatch(tool.action(), window, cx).is_err() {
                            return done(
                                json!({"ok": false, "annotationTool": self.agent_tool_name()}),
                            );
                        }
                    }
                    Some(_) => {}
                }
                let ok = self.editor.tool == tool;
                let mut out = json!({"annotationTool": self.agent_tool_name()});
                if !ok {
                    out["ok"] = false.into();
                }
                done(out)
            }
            "annotation.create_note_at_point" => {
                let page_no = self.agent_page_input(input, id)?;
                let x = number_or(input, &["pageX", "x"]).clamp(0.0, 1.0);
                let y = number_or(input, &["pageY", "y"]).clamp(0.0, 1.0);
                let page = self.pages()[page_no - 1];
                let at = geometry::pdf_point(page, [x, y]);
                let (color, _) = self.tool_style(
                    Action::Reader(crate::shell::catalog::Command::QuickNote),
                    cx,
                );
                let draft = NoteDraft::sticky(page_no as u32 - 1, page, at, color)
                    .map_err(|e| e.message)?;
                let id = draft.id().to_owned();
                self.agent_edit("note-added", cx, |edits| edits.accept_sticky(draft))?;
                let summary = self.agent_summary(&id);
                done(
                    json!({"created": true, "annotationId": id, "pageNumber": page_no,
                    "note": summary, "markerRect": summary["markerRect"]}),
                )
            }
            "annotation.create_text_markup" => {
                let page_no = self.agent_page_input(input, id)?;
                let markup = ["markup", "tool", "kind"]
                    .iter()
                    .find_map(|k| string(input, k))
                    .unwrap_or("highlight");
                let (subtype, action) = match markup {
                    "underline" => ("Underline", Action::Underline),
                    "strikethrough" => ("StrikeOut", Action::StrikeOut),
                    "squiggly" => ("Squiggly", Action::Squiggly),
                    _ => ("Highlight", Action::Highlight),
                };
                let quads: Vec<[f64; 8]> = input
                    .get("quads")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|quad| serde_json::from_value(quad.clone()).ok())
                    .collect();
                if quads.is_empty() {
                    return Err(format!(
                        "annotation.create_text_markup found no text to mark on page {page_no}."
                    ));
                }
                let (color, opacity) = self.tool_style(action, cx);
                let color = color.to_owned();
                let page = self.pages()[page_no - 1];
                let id = self.agent_edit("highlight", cx, |edits| {
                    edits.markup(subtype, page_no as u32 - 1, page, &quads, &color, opacity)
                })?;
                done(
                    json!({"created": true, "markup": markup, "pageNumber": page_no,
                    "text": input.get("matchedText").cloned().unwrap_or(Value::Null),
                    "occurrence": input.get("occurrence").cloned().unwrap_or(json!(1)),
                    "annotation": self.agent_summary(&id)}),
                )
            }
            "annotation.create_shape" => done(self.agent_shape(input, cx)?),
            _ => Err(format!("Unsupported EVB agent action: {id}")),
        }
    }

    /// The one-based page of `page`/`pageNumber`, else the current page.
    pub(super) fn agent_page_input(
        &self,
        input: &Map<String, Value>,
        id: &str,
    ) -> Result<usize, String> {
        let page = number(input, "page")
            .or_else(|| number(input, "pageNumber"))
            .unwrap_or(self.page as f64);
        crate::assistant::mcp::page_number(Some(page), self.pages().len() as u64, id)
            .map(|p| p as usize)
    }

    /// `createShapeAnnotation`: the figure from normalized page geometry, in the shape tools' style.
    fn agent_shape(
        &mut self,
        input: &Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        use super::super::figures::{Figure, Sketch};
        let id = "annotation.create_shape";
        let page_no = self.agent_page_input(input, id)?;
        let tool = ["shape", "tool", "kind"]
            .iter()
            .find_map(|k| string(input, k))
            .unwrap_or_default();
        let start = start(input).ok_or(
            "annotation.create_shape requires normalized input.x and input.y coordinates.",
        )?;
        let clamp = |[x, y]: [f64; 2]| [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)];
        let page_index = page_no as u32 - 1;
        // One value the writer refuses would stop every later Save of the document.
        let positive = |key| number(input, key).filter(|n| *n > 0.);
        let opacity = positive("opacity").map(|n| n.min(1.));
        let width = positive("strokeWidth");
        let color = string(input, "color").and_then(crate::shell::settings::normalize_hex_rgb_opt);
        if tool == "draw" {
            let mut lines = strokes(input);
            if lines.is_empty() {
                lines.push(points(input.get("points")));
            }
            let lines: Vec<Vec<[f64; 2]>> = lines
                .into_iter()
                .map(|line| line.into_iter().map(clamp).collect())
                .collect();
            let (default_color, default_opacity) = self.tool_style(Action::Draw, cx);
            let color = color.unwrap_or_else(|| default_color.to_owned());
            let width = width.unwrap_or_else(|| {
                cx.global::<crate::shell::settings::Settings>()
                    .active
                    .annotation_styles
                    .ink_thickness
            });
            let opacity = opacity.unwrap_or(default_opacity);
            let ids = self.agent_edit("ink-added", cx, |edits| {
                lines
                    .iter()
                    .map(|line| {
                        edits.ink(
                            page_index,
                            std::slice::from_ref(line),
                            &color,
                            width,
                            opacity,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            })?;
            let shape = ids.last().map_or(Value::Null, |id| self.agent_summary(id));
            return Ok(json!({"created": true, "shape": shape,
                "shapes": ids.iter().map(|id| self.agent_summary(id)).collect::<Vec<_>>()}));
        }
        let figure = match tool {
            "rectangle" => Figure::Rectangle,
            "circle" => Figure::Circle,
            "line" => Figure::Line,
            _ => Figure::Arrow,
        };
        let listed = points(input.get("points"));
        let end = match (number(input, "x2").or_else(|| number(input, "endX")), number(input, "y2").or_else(|| number(input, "endY"))) {
            (Some(x), Some(y)) => [x, y],
            _ => match (number(input, "width"), number(input, "height"), listed.get(1)) {
                (Some(w), Some(h), _) => [start[0] + w, start[1] + h],
                (_, _, Some(second)) => *second,
                _ => return Err("annotation.create_shape requires input.width and input.height, or an end point.".into()),
            },
        };
        let sketch = Sketch {
            page_index,
            figure,
            start: clamp(start),
            end: clamp(end),
        };
        if !sketch.large_enough() {
            return Err("Shape geometry is too small or invalid.".into());
        }
        let mut fields = self.sketch_fields(&sketch, cx);
        if let Some(color) = color {
            fields["strokeColor"] = color.into();
        }
        if let Some(width) = width {
            fields["strokeWidth"] = width.into();
        }
        if let Some(opacity) = opacity {
            fields["opacity"] = opacity.into();
        }
        if matches!(figure, Figure::Rectangle | Figure::Circle) {
            match input.get("fillColor") {
                Some(Value::Null) => fields["fill"] = Value::Null,
                Some(Value::String(fill)) => {
                    fields["fill"] = crate::shell::settings::normalize_hex_rgb_opt(fill)
                        .map_or(Value::Null, Into::into)
                }
                _ => {}
            }
        }
        let id = self.agent_edit("shape-added", cx, |edits| {
            edits.create(Kind::Shape, page_index, fields)
        })?;
        Ok(json!({"created": true, "shape": self.agent_summary(&id)}))
    }
}

fn number_or(input: &Map<String, Value>, keys: &[&str]) -> f64 {
    keys.iter().find_map(|k| number(input, k)).unwrap_or(0.0)
}
