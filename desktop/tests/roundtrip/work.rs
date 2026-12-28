//! Unsaved work through the app's own history and drafts. The table in
//! `scripts/release/roundtrip/work.ts` says what to do and what both apps must show.
use super::{Sandbox, reader::Mode, writer};
use crate::{
    engine,
    history::{
        annotations::{Entity, Kind},
        metadata::{Metadata, Opening},
    },
    layout::PageBox,
    pilot_edit::{NoteDraft, NoteDrafts, PilotEdit, geometry::Rect},
    store::{
        directory::{Change, DocumentDirectory, Init, Mutation, Name, Source},
        manifest::PreparedOpen,
    },
    workspace::checkpoint::{Checkpoints, Stored, TabState, Workspace},
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const TAB: &str = "tab-1";
const PAGE: PageBox = PageBox {
    view_box: [0., 0., 600., 800.],
    rotation: 0,
    user_unit: 1.,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Work {
    added: Vec<Added>,
    /// So many of the last added ones are only typed; the first of them had `accepted` before.
    #[serde(default)]
    editing: usize,
    accepted: Option<String>,
    /// Only the released app records a Save that raced with the change in a way of its own.
    #[serde(rename = "raced")]
    _raced: Option<bool>,
    #[serde(default)]
    saved: Vec<Option<String>>,
    label: Option<Label>,
    metadata: Option<Parts>,
    rewrite: Option<Rewrite>,
}

/// The accepted text of the saved label, if any, and what its editor holds after it was opened again.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Label {
    accepted: Option<String>,
    text: String,
    font_size: Value,
    color: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Added {
    kind: Kind,
    page_index: u32,
    author: Option<String>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

/// Bookmarks, page labels and the opening page by name; a part that is not there is not touched.
pub(super) type Parts = Map<String, Value>;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Rewrite {
    Before,
    Recognized,
    Decrypted,
}

fn with_parts(mut metadata: Metadata, parts: &Parts) -> Metadata {
    for (key, value) in parts {
        let given = value.clone();
        match key.as_str() {
            "bookmarks" => metadata.bookmarks = Some(serde_json::from_value(given).unwrap()),
            "pageLabels" => metadata.labels = Some(serde_json::from_value(given).unwrap()),
            "openingPage" => {
                let page: Option<u32> = serde_json::from_value(given).unwrap();
                metadata.opening = Some(Opening(page.map(|page| page - 1)));
            }
            _ => panic!("unknown part {key}"),
        }
    }
    metadata
}

/// What a read of the opaque document reports.
pub(super) struct Read {
    annotations: Vec<Entity>,
    metadata: Metadata,
}

impl Read {
    pub(super) fn new(annotations: Value, metadata: &Parts) -> Self {
        Self {
            annotations: serde_json::from_value(annotations).unwrap(),
            metadata: with_parts(Metadata::default(), metadata),
        }
    }

    fn import(&self, edits: &mut PilotEdit, revision: u64) {
        edits
            .import_with_pages(self.annotations.clone(), &revision.to_string(), &[PAGE; 5])
            .unwrap();
        edits.import_metadata(self.metadata.clone());
    }
}

fn number(fields: &Map<String, Value>, key: &str) -> f64 {
    fields[key].as_f64().unwrap()
}

fn text(fields: &Map<String, Value>, key: &str) -> String {
    fields[key].as_str().unwrap().to_owned()
}

fn rect(value: &Value) -> Rect {
    serde_json::from_value(value.clone()).unwrap()
}

/// Makes the annotation as its tool does. The open editor is returned with its text typed, not accepted.
fn add(edits: &mut PilotEdit, added: &Added, typing: bool) -> Option<NoteDraft> {
    let Added {
        kind,
        page_index,
        fields,
        ..
    } = added;
    let draft = match kind {
        Kind::Shape if fields["tool"] == "draw" => {
            let paths = fields["strokes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|stroke| {
                    let points = stroke.as_array().unwrap().iter();
                    points
                        .map(|at| [at["x"].as_f64().unwrap(), at["y"].as_f64().unwrap()])
                        .collect()
                })
                .collect::<Vec<Vec<_>>>();
            edits
                .ink(
                    *page_index,
                    &paths,
                    &text(fields, "strokeColor"),
                    number(fields, "strokeWidth"),
                    number(fields, "opacity"),
                )
                .unwrap();
            return None;
        }
        Kind::Shape => {
            edits
                .create(Kind::Shape, *page_index, json!(fields))
                .unwrap();
            return None;
        }
        Kind::PlacedImage => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(fields["image"]["dataBase64"].as_str().unwrap())
                .unwrap();
            let image = PilotEdit::image_draft(*page_index, PAGE, &bytes).unwrap();
            edits.accept_image(image).unwrap();
            return None;
        }
        Kind::TextMarkup => {
            let quads = fields["quadPoints"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| {
                    let [left, bottom, right, top] = rect(line).pdf(PAGE).unwrap();
                    [left, top, right, top, left, bottom, right, bottom]
                })
                .collect::<Vec<_>>();
            let id = edits
                .markup(
                    &text(fields, "subtype"),
                    *page_index,
                    PAGE,
                    &quads,
                    &text(fields, "color"),
                    number(fields, "opacity"),
                )
                .unwrap();
            let comment = text(fields, "contents");
            if comment.is_empty() {
                return None;
            }
            let mut draft = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
            draft.text = comment;
            draft
        }
        Kind::Note => {
            // The tool puts the note around the clicked place.
            let [left, bottom, right, top] = rect(&fields["position"]).pdf(PAGE).unwrap();
            let clicked = [(left + right) / 2., (bottom + top) / 2.];
            let mut draft = NoteDraft::sticky(*page_index, PAGE, clicked, &text(fields, "color"))
                .unwrap()
                .authored(added.author.clone());
            draft.text = text(fields, "contents");
            draft
        }
        Kind::TextBox if typing => {
            let at = rect(&fields["rect"]).pdf(PAGE).unwrap();
            let mut draft = NoteDraft::new(*page_index, PAGE, at, number(fields, "fontSize"))
                .unwrap()
                .authored(added.author.clone());
            draft.text = text(fields, "text");
            draft
        }
        // Accepting a label lays it out with the engine, which opaque bytes do not have.
        Kind::TextBox => {
            edits
                .create(Kind::TextBox, *page_index, json!(fields))
                .unwrap();
            return None;
        }
    };
    if typing {
        return Some(draft);
    }
    edits.accept_sticky(draft).unwrap();
    None
}

/// The protected file at `original` as its open leaves it: the decrypted copy is the working revision.
fn open_decrypted(sandbox: &Sandbox, original: &Path, decrypted: &str) -> DocumentDirectory {
    let mut doc = DocumentDirectory::create(
        &sandbox.store,
        Name::File("report.pdf"),
        None,
        Init::Prepared(original, PreparedOpen::Decrypted),
    )
    .unwrap();
    let copy = Change::Rewrite {
        source: Source::Bytes(decrypted.as_bytes()),
        imported: false,
        open_only: true,
        destination: None,
    };
    doc.mutate(None, Mutation::new(copy)).unwrap();
    doc
}

/// The record of a window that shows the document in one tab, as the app writes it.
pub(super) fn show(sandbox: &Sandbox, id: &str, original: &Path, protected: bool) {
    let tab = TabState {
        file_name: Some("report.pdf".into()),
        source_ref: Some(original.to_str().unwrap().into()),
        was_encrypted: Some(protected),
        ..TabState::blank(TAB.into(), None)
    };
    let stored = Stored {
        partial: false,
        directories: [(TAB.into(), id.into())].into(),
        workspace: Workspace {
            native_placement: None,
            version: 1,
            captured_at: 1,
            active_pane_id: None,
            active_tab_id: Some(TAB.into()),
            layout: None,
            panes: Vec::new(),
            tabs: vec![tab],
            not_reopened: None,
            restoring: false,
        },
    };
    Checkpoints::new(sandbox.store.clone())
        .write("webcontents-7", &stored)
        .unwrap();
}

/// Does the work on `original` and leaves it as a crash would: in the drafts only. Whether the app
/// then holds the file as one with a password goes into its window's record.
pub(super) fn record(
    sandbox: &Sandbox,
    original: &Path,
    work: &Work,
    read: &Read,
    edited: &str,
) -> (String, bool) {
    let pages = |index: u32| (index < 5).then_some(PAGE);
    let mut revision = 1;
    let rewritten = match work.rewrite {
        Some(Rewrite::Before) => {
            let mut doc = DocumentDirectory::create(
                &sandbox.store,
                Name::File("report.pdf"),
                None,
                Init::Destination(original),
            )
            .unwrap();
            revision = writer::rewrite(&mut doc, edited);
            Some(doc)
        }
        Some(Rewrite::Decrypted) => {
            let doc = open_decrypted(sandbox, original, edited);
            revision = doc.snapshot().current.as_ref().unwrap().id;
            Some(doc)
        }
        Some(Rewrite::Recognized) | None => None,
    };
    let mut edits = match rewritten {
        Some(doc) => {
            PilotEdit::recover(original.to_owned(), &sandbox.store, doc, TAB, pages)
                .unwrap()
                .0
        }
        None => PilotEdit::new(original.to_owned(), Some(sandbox.store.clone())),
    };
    edits.set_author(work.added.iter().find_map(|added| added.author.clone()));
    read.import(&mut edits, revision);
    for (note, contents) in read.annotations.iter().zip(&work.saved) {
        let id = note.identity.id.as_str();
        match contents {
            Some(contents) => {
                let mut patch = Map::new();
                patch.insert("contents".into(), json!(contents));
                edits.update(id, patch).unwrap();
            }
            None => edits.remove(id).unwrap(),
        }
    }
    let mut notes = NoteDrafts::new();
    if let Some(label) = &work.label {
        let saved = edits.live().find(|e| e.kind == Kind::TextBox).unwrap();
        let id = saved.identity.id.clone();
        if let Some(accepted) = &label.accepted {
            let mut patch = Map::new();
            patch.insert("text".into(), json!(accepted));
            edits.update(&id, patch).unwrap();
        }
        let mut draft = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
        draft.text = label.text.clone();
        draft.restyle_label("fontSize", label.font_size.clone());
        draft.restyle_label("color", label.color.clone());
        notes.insert(TAB.into(), draft);
    }
    for (index, added) in work.added.iter().enumerate() {
        let first = work.added.len() - work.editing;
        let accepted = work.accepted.as_deref().filter(|_| index == first);
        let draft = match accepted {
            Some(accepted) => {
                let mut fields = added.fields.clone();
                fields.insert("text".into(), json!(accepted));
                let id = edits
                    .create(added.kind, added.page_index, json!(fields))
                    .unwrap();
                let mut draft = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
                draft.text = text(&added.fields, "text");
                Some(draft)
            }
            None => add(&mut edits, added, index >= first),
        };
        if let Some(draft) = draft {
            // This app has one open editor in each tab.
            let tab = match index - first {
                0 => TAB.to_owned(),
                more => format!("tab-{}", more + 1),
            };
            notes.insert(tab, draft);
        }
    }
    if let Some(parts) = &work.metadata {
        let next = with_parts(edits.metadata().clone(), parts);
        assert!(edits.set_metadata(next).unwrap());
    }
    let file = engine::file_revision(original).unwrap();
    if work.rewrite == Some(Rewrite::Recognized) {
        let basis = edits.ocr_basis().unwrap();
        let candidate = sandbox.root.join("tmp/recognized.pdf");
        fs::write(&candidate, edited).unwrap();
        edits
            .adopt_ocr(&basis, &file, &candidate, &notes, &|| false)
            .unwrap();
        return (edits.directory_id().unwrap(), edits.opened_decrypted());
    }
    let decrypted = edits.opened_decrypted();
    let permit = Arc::new(());
    let id = edits
        .store_drafts(&file, &notes, &Arc::downgrade(&permit))
        .unwrap()
        .unwrap();
    (id, decrypted)
}

/// Whether the drafts hold replayable work; the store scenarios write an opaque draft.
pub(super) fn recorded(doc: &DocumentDirectory) -> bool {
    doc.drafts()
        .unwrap()
        .is_some_and(|drafts| drafts["annotationRecovery"]["artifactId"] == "document-drafts")
}

/// The annotation and the typed text of every editor the record holds. The one of a comment on a markup lies in its
/// annotation in this app's own records, which name no working copy; the released app has no such place.
fn stored_editors(record: &Value) -> Vec<(String, String)> {
    let payload = &record["payload"];
    let folded = payload["entities"].as_array().unwrap().iter();
    let folded = folded
        .map(|entity| &entity["identity"]["draftEditor"]["draft"])
        .filter(|draft| record["workingCopyRef"].is_null() && draft.is_object());
    let drafts = payload["drafts"].as_array().unwrap().iter();
    let word = |value: &Value| value.as_str().unwrap().to_owned();
    drafts
        .chain(folded)
        .map(|draft| (word(&draft["annotationId"]), word(&draft["text"])))
        .collect()
}

/// The field a note's editor writes.
fn text_key(entity: &Entity) -> &'static str {
    match entity.kind {
        Kind::TextBox => "text",
        _ => "contents",
    }
}

fn reported(mut entity: Entity) -> Value {
    entity.materialize_image_data();
    json!(entity)
}

/// What the app shows after it reopens the document and replays the drafts over the same read. To claim, it then
/// stores the work again; to cancel, it closes every open editor without its text first.
pub(super) fn replay(sandbox: &Sandbox, doc: DocumentDirectory, mode: Mode) -> Value {
    let inputs: Value = serde_json::from_str(&std::env::var("RT_INPUTS").unwrap()).unwrap();
    let read = Read::new(inputs["saved"].clone(), inputs["read"].as_object().unwrap());
    let record = doc.drafts().unwrap().unwrap()["annotationRecovery"].take();
    let recorded = &record["payload"]["metadata"];
    let id = doc.id().to_owned();
    let source: PathBuf = doc.snapshot().destination.as_deref().unwrap().into();
    let file = engine::file_revision(&source);
    let revision = doc.snapshot().current.as_ref().map_or(1, |r| r.id);
    let pages = |index: u32| (index < 5).then_some(PAGE);
    let (mut edits, mut notes) =
        PilotEdit::recover(source, &sandbox.store, doc, TAB, pages).unwrap();
    assert!(!edits.changed_since_crash());
    read.import(&mut edits, revision);
    edits.reconcile_recovered_notes(&mut notes, &[PAGE; 5]);
    let lost = stored_editors(&record)
        .into_iter()
        .filter(|(id, text)| {
            let open = notes
                .values()
                .any(|note| note.id() == id && note.text == *text);
            let accepted = edits.live().any(|entity| {
                entity.identity.id == *id && entity.fields[text_key(entity)] == **text
            });
            !open && !accepted
        })
        .count();
    if mode == Mode::Cancel {
        // As `cancel_note` in the view does.
        notes.clear();
    }
    let editors = notes
        .values()
        .map(|note| {
            let accepted = edits.get(note.id()).cloned().map(reported);
            json!({"annotationId": note.id(), "accepted": accepted})
        })
        .collect::<Vec<_>>();
    let mut shown = edits
        .live()
        .cloned()
        .map(|entity| (entity.identity.id.clone(), entity))
        .collect::<std::collections::BTreeMap<_, _>>();
    for note in notes.values() {
        let entity = shown
            .entry(note.id().to_owned())
            .or_insert_with(|| note.annotation().clone());
        let key = text_key(entity);
        entity.fields.insert(key.into(), json!(note.text));
        if entity.kind == Kind::TextBox {
            entity
                .fields
                .insert("rect".into(), json!(note.marker().unwrap()));
            for key in ["color", "fontSize"] {
                let value = note.label_field(key).unwrap().clone();
                entity.fields.insert(key.into(), value);
            }
        }
    }
    let annotations = shown.into_values().map(reported).collect::<Vec<_>>();
    // A part the draft repeats counts as changed too, so that nobody records what the user left alone.
    let now = edits.metadata();
    let mut metadata = Parts::new();
    if recorded.get("bookmarks").is_some() || now.bookmarks != read.metadata.bookmarks {
        metadata.insert("bookmarks".into(), json!(now.bookmarks));
    }
    if recorded.get("pageLabels").is_some() || now.labels != read.metadata.labels {
        metadata.insert("pageLabels".into(), json!(now.labels));
    }
    if recorded.get("openingPage").is_some() || now.opening != read.metadata.opening {
        let page = now.opening.unwrap().0.map(|index| index + 1);
        metadata.insert("openingPage".into(), json!(page));
    }
    if matches!(mode, Mode::Claim | Mode::Cancel) {
        let permit = Arc::new(());
        let stored = edits
            .store_drafts(&file.unwrap(), &notes, &Arc::downgrade(&permit))
            .unwrap();
        assert_eq!(stored, Some(id));
    }
    json!({
        "annotations": annotations,
        "editors": editors,
        "metadata": metadata,
        "lostEditors": lost,
    })
}
