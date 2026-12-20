//! M08's two creation commands on M13's semantic history. Keep this session when reopening a saved copy.
//! The field owns its draft until FreeText admission succeeds. The engine work of FreeText and Save runs on
//! a worker, never on the UI thread; what joins the history is decided on the UI thread against the history
//! the document holds then, so an edit in a linked view during a Save stays unsaved (M14, row 3 of section
//! 3.6). Save publishes through the document store, and unsaved edits are kept there as drafts for a crash.
use crate::{
    engine::{self, Error, Scratch},
    history::{
        annotations::{Binding, Entity, Identity as EntityIdentity, Kind},
        document::{DocumentHistory, PendingSave, Settled},
        plan::Operation,
    },
    layout::PageBox,
    store::{
        self, Store, StoreError,
        directory::{
            Change, DocumentDirectory, DraftGuard, DraftResult, Init, Mutation, Name, SaveOptions,
            SaveResult, Source,
        },
    },
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

mod geometry;
#[cfg(test)]
mod tests;

/// The durable identity a saved annotation is found by again: its `/NM` and page.
#[derive(Clone, PartialEq)]
struct Identity {
    name: String,
    page_index: u32,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// The engine's mutation for one live annotation.
fn mutation(entity: &Entity) -> Value {
    let name = &entity.identity.id;
    let page_index = entity.page_index;
    let created = &entity.fields["createdAt"];
    let field = |key: &str| entity.fields.get(key).cloned().unwrap_or(Value::Null);
    match entity.kind {
        Kind::TextMarkup => json!({
            "source": "editor", "appAnnotationId": name, "subtype": "Highlight",
            "pageIndex": page_index, "markerRect": field("bounds"), "markupGeometry": field("lines"),
            "color": "#ffdf40", "opacity": 0.5, "createdAt": created, "modifiedAt": created
        }),
        _ => json!({
            "stableKey": name, "pageIndex": page_index, "text": field("text"), "rect": field("rect"),
            "rotation": 0, "fontSize": field("fontSize"), "color": [17, 24, 39],
            "createdAt": created, "modifiedAt": created
        }),
    }
}

fn entity(kind: Kind, page_index: u32, fields: Value) -> Entity {
    let Value::Object(mut fields) = fields else {
        unreachable!("fields are an object")
    };
    fields.insert("createdAt".into(), now().into());
    fields.insert("modifiedAt".into(), Value::Null);
    Entity {
        kind,
        identity: EntityIdentity {
            id: unique_name(),
            pdf_ref: None,
        },
        page_index,
        revision: 0,
        persisted_revision: -1,
        deleted: false,
        author: None,
        materialized: false,
        fields,
    }
}

#[derive(PartialEq)]
pub struct Appearance {
    pub digest: String,
    pub document: String,
}

#[derive(Clone)]
pub struct Note {
    pub name: String,
    pub page: usize,
    pub rect: [f64; 4],
    pub text: String,
}

#[derive(Default)]
pub(crate) struct NoteEdits {
    pub added: Option<Note>,
    pub removed: Vec<(usize, String)>,
}

#[derive(Clone, Copy)]
struct Target {
    page_index: u32,
    object_number: u32,
    generation_number: u16,
}

/// The compact reference the view engine's edit slices name (`12R`, `12R1`).
fn compact_reference(pdf_ref: &str) -> Option<String> {
    let (object, generation) = pdf_ref.strip_suffix(" R")?.split_once(' ')?;
    Some(match generation {
        "0" => format!("{object}R"),
        _ => format!("{object}R{generation}"),
    })
}

/// What one Save did, for the user.
#[derive(Debug, PartialEq)]
pub enum Saved {
    Done,
    /// Written; another program changed the file meanwhile, and its bytes were kept here.
    KeptOriginal(PathBuf),
    /// Written, but recording it failed; recovery settles it on the next start.
    Unacknowledged,
}

/// One document's store directory, created at the first Save or the first unsaved edit, whichever comes
/// first. Every copy of a document's edits shares this slot, so a Save and a drafts write never create two.
struct Slot {
    store: Option<Store>,
    directory: Mutex<Option<DocumentDirectory>>,
}

#[derive(Clone)]
pub struct PilotEdit {
    /// The file as opened, until the document has a store directory with a destination.
    source: PathBuf,
    /// One directory per document, behind a lock: every call on it takes `&mut`.
    document: Arc<Slot>,
    history: DocumentHistory,
    /// An interrupted Save can leave the sole copy of the edits in the
    /// working bytes, with no annotation commands left to replay.
    unpublished: bool,
    /// Display previews of FreeText notes by annotation id; the saved note is generated from its text.
    appearances: HashMap<String, Arc<Appearance>>,
    /// Bumped by every change to the history: the drafts a crash checkpoint holds name it.
    generation: u64,
}

/// A FreeText note checked by the engine off the UI thread, before it joins the history.
pub struct PreparedNote {
    entity: Entity,
    appearance: Arc<Appearance>,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the preview PDF the process tests inspect")
    )]
    bytes: Vec<u8>,
}

/// A Save frozen on the UI thread (S1); `run` does the writing on a worker. Edits made meanwhile, in this
/// view or a linked one, get later revisions and stay unsaved when `finish_save` settles it.
pub struct SaveTicket {
    source: PathBuf,
    revision: String,
    document: Arc<Slot>,
    save_as: Option<PathBuf>,
    pending: PendingSave,
    deletes: Vec<Identity>,
    written: Vec<Entity>,
}

enum Outcome {
    Published(Vec<Binding>),
    Working(Vec<Binding>),
    Unwritten,
}

pub struct SaveDone {
    pending: PendingSave,
    outcome: Outcome,
    result: Result<Saved, Error>,
}

/// A note being written that has not been added yet, kept with the drafts for a crash (P11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteDraft {
    pub page: usize,
    pub rect: [f64; 4],
    pub text: String,
}

/// Compositions belong to the stable tab, including through a transfer.
pub type NoteDrafts = std::collections::BTreeMap<String, NoteDraft>;

fn ensure_directory<'a>(
    slot: &'a mut Option<DocumentDirectory>,
    store: Option<&Store>,
    source: &Path,
    revision: &str,
) -> Result<&'a mut DocumentDirectory, Error> {
    if slot.is_none() {
        if engine::file_revision(source)? != revision {
            return Err(Error::new(
                "revision",
                "The source changed. Your edits are still open.",
            ));
        }
        let store =
            store.ok_or_else(|| Error::new("store", "No document store for this session"))?;
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        *slot = Some(
            DocumentDirectory::create(store, Name::File(&name), None, Init::Destination(source))
                .map_err(store_error)?,
        );
    }
    Ok(slot.as_mut().unwrap())
}

impl PilotEdit {
    pub fn new(source: PathBuf, store: Option<Store>) -> Self {
        Self {
            source,
            document: Arc::new(Slot {
                store,
                directory: Mutex::new(None),
            }),
            history: DocumentHistory::default(),
            unpublished: false,
            appearances: HashMap::new(),
            generation: 0,
        }
    }

    /// A document reopened from its store directory after a crash: recovery has run, and its drafts come
    /// back into the history once (no double replay). The note being written, if any, is returned.
    pub fn recover(
        source: PathBuf,
        store: &Store,
        directory: DocumentDirectory,
        tab: &str,
    ) -> Result<(Self, NoteDrafts), String> {
        let drafts = directory.state().drafts;
        let revision = directory.snapshot().current.as_ref().map_or(1, |r| r.id);
        let mut edits = Self::new(source, Some(store.clone()));
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.directory.lock().unwrap() = Some(directory);
        let Some(drafts) = drafts else {
            return Ok((edits, NoteDrafts::new()));
        };
        let (entities, notes) = Self::decode_drafts(&drafts, revision, tab)?;
        edits.history.recover(entities);
        Ok((edits, notes))
    }

    pub(crate) fn decode_drafts(
        drafts: &Value,
        revision: u64,
        tab: &str,
    ) -> Result<(Vec<Entity>, NoteDrafts), String> {
        let envelope = &drafts["annotationRecovery"];
        let payload = &envelope["payload"];
        let expected = revision.to_string();
        if envelope["workingByteRevision"] != "native"
            && envelope["workingByteRevision"].as_str() != Some(expected.as_str())
        {
            return Err("Drafts belong to a different working revision".to_owned());
        }
        if payload["native"] != 1 {
            return Err("Unsupported annotation recovery data".to_owned());
        }
        let entities = serde_json::from_value(payload["entities"].clone())
            .map_err(|error| error.to_string())?;
        let mut notes = NoteDrafts::new();
        if let Some(value) = payload.get("noteDrafts") {
            notes = serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        } else if !payload["noteDraft"].is_null() {
            // The first native drafts predate linked views.
            let note = serde_json::from_value(payload["noteDraft"].clone())
                .map_err(|error| error.to_string())?;
            notes.insert(tab.to_owned(), note);
        }
        Ok((entities, notes))
    }

    /// Generates the display previews recovered notes need; the engine runs, so call it on a worker.
    pub fn regenerate_previews(&mut self, page: impl Fn(u32) -> Option<PageBox>) {
        let notes: Vec<Entity> = self
            .pending()
            .filter(|entity| entity.kind == Kind::TextBox)
            .filter(|entity| !self.appearances.contains_key(&entity.identity.id))
            .cloned()
            .collect();
        for note in notes {
            if let Some(page) = page(note.page_index)
                && let Ok((appearance, _)) = preview(&note, page)
            {
                self.appearances
                    .insert(note.identity.id.clone(), appearance);
            }
        }
    }

    /// Where the document's bytes are published: the store's destination once it has one.
    pub fn source(&self) -> PathBuf {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|document| document.state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from)
    }

    /// The document's store directory, once it has one.
    pub fn directory_id(&self) -> Option<String> {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .map(|document| document.id().to_owned())
    }

    /// Whether a plain Save must ask for a new name: a protected signed original, or no destination.
    pub fn needs_save_as(&self) -> bool {
        self.document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|document| {
                let state = document.state();
                state.destination.is_none() || state.protected_original.is_some()
            })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The working revision, leased for a view, while it holds edits its destination lacks: after a
    /// refused publication. The view then shows what the next Save would publish.
    pub fn working(&self) -> Option<store::lease::ReadLease> {
        let document = self.document.directory.lock().unwrap();
        let document = document.as_ref()?;
        let state = document.state();
        (state.dirty && state.current.is_some())
            .then(|| document.lease_current())
            .flatten()
    }

    /// Zero-based page. Quads are in PDF user space, TL TR BL BR.
    pub fn highlight(
        &mut self,
        page_index: u32,
        page: PageBox,
        quads: &[[f64; 8]],
    ) -> Result<(), Error> {
        let (bounds, lines) = geometry::markers(page, quads)?;
        let fields =
            json!({ "subtype": "Highlight", "bounds": bounds, "lines": lines, "quads": quads });
        self.push(entity(Kind::TextMarkup, page_index, fields))
    }

    /// Checks a committed field value, never preedit, against the engine's font shaper; runs the engine,
    /// so call it on a worker. Rect is [left, bottom, right, top] in PDF user space.
    pub fn prepare_note(
        page_index: u32,
        page: PageBox,
        rect: [f64; 4],
        font_size: f64,
        draft: &str,
    ) -> Result<PreparedNote, Error> {
        if draft.trim().is_empty() {
            return Err(Error::new("free-text", "Enter text for this FreeText note"));
        }
        let note = entity(
            Kind::TextBox,
            page_index,
            json!({ "text": draft, "rect": rect, "fontSize": font_size }),
        );
        let (appearance, bytes) = preview(&note, page)?;
        Ok(PreparedNote {
            entity: note,
            appearance,
            bytes,
        })
    }

    /// Adds a checked note to the history the document holds now.
    pub fn accept_note(&mut self, note: PreparedNote) -> Result<(), Error> {
        self.admit(&note.entity)?;
        self.appearances
            .insert(note.entity.identity.id.clone(), note.appearance);
        self.push(note.entity)
    }

    /// `prepare_note` then `accept_note`, for one owner of the history.
    #[cfg(test)]
    pub fn free_text(
        &mut self,
        page_index: u32,
        page: PageBox,
        rect: [f64; 4],
        font_size: f64,
        draft: &str,
    ) -> Result<Vec<u8>, Error> {
        self.admit_kind(Kind::TextBox)?;
        let note = Self::prepare_note(page_index, page, rect, font_size, draft)?;
        let bytes = note.bytes.clone();
        self.accept_note(note)?;
        Ok(bytes)
    }

    fn live(&self) -> impl Iterator<Item = &Entity> {
        self.history
            .annotations()
            .list()
            .filter(|entity| !entity.deleted)
    }

    fn admit(&self, entity: &Entity) -> Result<(), Error> {
        self.admit_kind(entity.kind)
    }

    fn admit_kind(&self, kind: Kind) -> Result<(), Error> {
        if self.live().any(|live| live.kind == kind) {
            return Err(Error::new(
                "pilot-limit",
                "The pilot supports one highlight and one FreeText note",
            ));
        }
        Ok(())
    }

    fn push(&mut self, entity: Entity) -> Result<(), Error> {
        self.admit(&entity)?;
        self.history
            .create(entity)
            .map_err(|error| Error::new("history", error))?;
        self.generation += 1;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self) -> bool {
        let changed = self.history.undo();
        self.generation += u64::from(changed);
        changed
    }

    pub fn redo(&mut self) -> bool {
        let changed = self.history.redo();
        self.generation += u64::from(changed);
        changed
    }

    pub fn dirty(&self) -> bool {
        self.unpublished || self.history.dirty()
    }

    /// Live annotations the working bytes do not hold yet.
    fn pending(&self) -> impl Iterator<Item = &Entity> {
        self.live().filter(|entity| entity.is_dirty())
    }

    /// Saved annotations a later undo removed, by page and compact reference.
    fn removed(&self) -> impl Iterator<Item = (u32, String)> + '_ {
        self.history
            .annotations()
            .list()
            .filter(|entity| entity.deleted)
            .filter_map(|entity| {
                let reference = compact_reference(entity.identity.pdf_ref.as_deref()?)?;
                Some((entity.page_index, reference))
            })
    }

    pub fn highlight_overlay(&self) -> Option<(usize, Vec<[f64; 8]>)> {
        self.pending()
            .find(|entity| entity.kind == Kind::TextMarkup)
            .map(|entity| {
                let quads =
                    serde_json::from_value(entity.fields["quads"].clone()).unwrap_or_default();
                (entity.page_index as usize + 1, quads)
            })
    }

    pub fn note(&self) -> Option<Note> {
        self.live()
            .find(|entity| entity.kind == Kind::TextBox)
            .map(|entity| Note {
                name: entity.identity.id.clone(),
                page: entity.page_index as usize + 1,
                rect: serde_json::from_value(entity.fields["rect"].clone()).unwrap_or_default(),
                text: entity.fields["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
    }

    /// Saved notes are read back from the opened PDF. Only overlay the
    /// difference between that revision and the current undo position.
    pub fn note_edits(&self) -> NoteEdits {
        let added = self.note().filter(|note| {
            self.history
                .annotations()
                .get(&note.name)
                .is_some_and(|entity| entity.identity.pdf_ref.is_none())
        });
        let removed = self
            .removed()
            .map(|(page_index, reference)| (page_index as usize + 1, reference))
            .collect();
        NoteEdits { added, removed }
    }

    /// Only the page that owns an annotation may receive its edit slice.
    /// The view engine resolves saved objects against this open revision.
    pub fn displays(&self) -> impl Iterator<Item = (u32, Value)> + '_ {
        self.removed()
            .map(|(page_index, _)| page_index)
            .chain(self.pending().map(|entity| entity.page_index))
            .map(|page_index| page_index + 1)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|page| self.display(page).map(|slice| (page, slice)))
    }

    fn pending_appearance(&self) -> Option<(&Entity, &Arc<Appearance>)> {
        self.pending()
            .filter(|entity| entity.kind == Kind::TextBox)
            .find_map(|entity| Some((entity, self.appearances.get(&entity.identity.id)?)))
    }

    pub fn appearance(&self) -> Option<Arc<Appearance>> {
        self.pending_appearance().map(|(_, pdf)| pdf.clone())
    }

    /// The saved annotation is generated from its text, independently of
    /// the display PDF. Keep the command and its history on a preview failure.
    pub fn discard_preview(&mut self, rejected: &str) -> bool {
        let before = self.appearances.len();
        self.appearances.retain(|_, pdf| pdf.digest != rejected);
        self.appearances.len() != before
    }

    fn display(&self, page: u32) -> Option<Value> {
        let mut entries: Vec<Value> = self
            .removed()
            .filter(|(page_index, _)| page_index + 1 == page)
            .map(|(_, reference)| json!({"action":"delete", "id":reference}))
            .collect();
        let mut documents = Vec::new();
        if let Some((entity, pdf)) = self.pending_appearance()
            && entity.page_index + 1 == page
        {
            documents.push(format!("sha256:{}", pdf.digest));
            entries.push(json!({"action":"append", "id":entity.identity.id,
                "appearanceDocument":0, "appearanceIndex":0}));
        }
        (!entries.is_empty()).then(|| {
            json!({"intent":"display",
            "edits":{"documents":documents,"entries":entries}})
        })
    }

    /// What a crash checkpoint keeps of this document: the annotations that differ from the saved file,
    /// and the note being written. `None` when nothing is unsaved.
    pub fn drafts(&self, notes: &NoteDrafts) -> Option<Value> {
        let entities: Vec<&Entity> = self
            .history
            .annotations()
            .list()
            .filter(|entity| entity.is_dirty() || entity.deleted)
            .collect();
        if !self.history.dirty() && notes.is_empty() {
            return None;
        }
        Some(json!({"annotationRecovery": {
            "artifactId": format!("native-{}", self.generation),
            "documentInstanceId": self.directory_id().unwrap_or_default(),
            "workingCopyRef": null,
            "workingByteRevision": "native",
            "annotationMutationGeneration": self.generation,
            "payload": {"native": 1, "entities": entities, "noteDrafts": notes},
        }}))
    }

    /// Stores `drafts` in the document's directory, creating it for the first unsaved edit; `None` clears
    /// them. Opening a file leaves nothing in the profile; editing it does, as in the old app.
    pub fn store_drafts(
        &self,
        revision: &str,
        drafts: Option<Value>,
        permit: &std::sync::Weak<()>,
    ) -> Result<(), Error> {
        let mut slot = self.document.directory.lock().unwrap();
        // Check under the same lock as Save and retire. A delayed snapshot
        // cannot put consumed edits back or recreate a discarded directory.
        if permit.strong_count() == 0 {
            return Ok(());
        }
        if slot.is_none() && drafts.is_none() {
            return Ok(());
        }
        let document = ensure_directory(
            &mut slot,
            self.document.store.as_ref(),
            &self.source,
            revision,
        )?;
        if document.state().drafts.is_none() && drafts.is_none() {
            return Ok(());
        }
        let expected = document.state().current.map(|current| current.id);
        match document
            .set_drafts(expected, drafts, DraftGuard::default())
            .map_err(store_error)?
        {
            DraftResult::Stored(_) => Ok(()),
            DraftResult::Stale { .. } => Err(Error::new("drafts", "the document changed")),
        }
    }

    /// Removes the document's directory when its last view closes: always after the reader discarded the
    /// unsaved work, otherwise only when the store holds nothing unsettled (an unacknowledged publish stays
    /// for the next start to settle).
    pub fn retire(&self, discarded: bool) -> Result<(), Error> {
        let mut slot = self.document.directory.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|document| discarded || !document.snapshot().needs_publication())
            && let Some(document) = slot.take()
        {
            document.remove().map_err(store_error)?;
        }
        Ok(())
    }

    /// S1 for Save, or Save As to `save_as`, against the byte revision `revision` the view read.
    pub fn begin_save(
        &mut self,
        save_as: Option<&Path>,
        revision: &str,
    ) -> Result<SaveTicket, Error> {
        if !self.dirty() {
            return Err(Error::new(
                "unchanged",
                "There are no pending edits to save",
            ));
        }
        let token = match self.document.directory.lock().unwrap().as_ref() {
            Some(document) => {
                let state = document.state();
                format!(
                    "{}:{}",
                    state.current.map_or(0, |current| current.id),
                    state.byte_revision
                )
            }
            None => "0:0".to_owned(),
        };
        let pending = self.history.begin_save(Some(token));
        let annotations = self.history.annotations();
        let mut deletes = Vec::new();
        let mut written = Vec::new();
        for step in &pending.plan.steps {
            let Some(entity) = annotations.get(&step.annotation_id) else {
                continue;
            };
            match step.operation {
                Operation::DeleteAnnotation => deletes.push(Identity {
                    name: step.annotation_id.clone(),
                    page_index: entity.page_index,
                }),
                Operation::WriteTextMarkup | Operation::WriteFreeTextContents => {
                    written.push(entity.clone())
                }
                _ => {}
            }
        }
        Ok(SaveTicket {
            source: self.source.clone(),
            revision: revision.to_owned(),
            document: self.document.clone(),
            save_as: save_as.map(Path::to_owned),
            pending,
            deletes,
            written,
        })
    }

    /// S5: records what the store did, on the history the document holds now.
    pub fn finish_save(&mut self, done: SaveDone) -> Result<Saved, Error> {
        let settled = match &done.outcome {
            Outcome::Published(bindings) => Settled::Published(bindings),
            Outcome::Working(bindings) => Settled::Working(bindings),
            Outcome::Unwritten => Settled::Unwritten,
        };
        self.history
            .settle(done.pending, settled)
            .map_err(|error| Error::new("history", error))?;
        match done.outcome {
            Outcome::Published(_) => self.unpublished = false,
            Outcome::Working(_) => self.unpublished = true,
            Outcome::Unwritten => {}
        }
        self.generation += 1;
        done.result
    }

    /// Save As `destination` through the store, as one owner: `begin_save`, `run`, `finish_save`.
    #[cfg(test)]
    pub fn save(&mut self, save_as: Option<&Path>, revision: &str) -> Result<Saved, Error> {
        let ticket = self.begin_save(save_as, revision)?;
        let done = ticket.run();
        self.finish_save(done)
    }
}

/// The FreeText preview the engine shapes for `note`: the same portable shaper that will write it. Its
/// one-page PDF also serves as a display edit slice.
fn preview(note: &Entity, page: PageBox) -> Result<(Arc<Appearance>, Vec<u8>), Error> {
    let job = json!({"kind": "pdf-operation", "options": {
        "operation": "textBoxAppearance", "payload": {
            "page": {"view": page.view_box, "rotation": page.rotation, "userUnit": page.user_unit},
            "textBoxes": [{"textBox": mutation(note)}]
        }
    }});
    let scratch = Scratch::create()?;
    let preview = engine::run(&[], &scratch, job).map_err(|mut error| {
        error.message.push_str(". The FreeText draft was kept.");
        error
    })?;
    let preview = preview
        .output
        .ok_or_else(|| Error::new("protocol", "Missing FreeText preview"))?;
    let bytes = std::fs::read(preview)?;
    let document = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let digest = Sha256::digest(document.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((Arc::new(Appearance { digest, document }), bytes))
}

impl SaveTicket {
    /// The engine writes the frozen edits onto the document's current bytes; the store commits them as
    /// the working revision (S2a) and publishes. Runs on a worker, holding the document's directory.
    pub fn run(self) -> SaveDone {
        let Self {
            source,
            revision,
            document,
            save_as,
            pending,
            deletes,
            written,
        } = self;
        let mut slot = document.directory.lock().unwrap();
        crate::store::drill::delay_at("save-run");
        let (outcome, result) =
            match ensure_directory(&mut slot, document.store.as_ref(), &source, &revision) {
                Ok(document) => publish(document, save_as.as_deref(), &deletes, &written),
                Err(error) => (Outcome::Unwritten, Err(error)),
            };
        SaveDone {
            pending,
            outcome,
            result,
        }
    }
}

fn publish(
    document: &mut DocumentDirectory,
    save_as: Option<&Path>,
    deletes: &[Identity],
    written: &[Entity],
) -> (Outcome, Result<Saved, Error>) {
    let state = document.state();
    let expected = state.current.as_ref().map(|current| current.id);
    let lease = document.lease_current();
    let input = match (&lease, &state.destination) {
        (Some(lease), _) => lease.path.clone(),
        (None, Some(destination)) => PathBuf::from(destination),
        (None, None) => {
            return (
                Outcome::Unwritten,
                Err(Error::new("save", "The document has no bytes to edit")),
            );
        }
    };
    // After a refused publication the working revision already holds every edit: publish it as it is.
    let output = if deletes.is_empty() && written.is_empty() {
        drop(lease);
        None
    } else {
        match write(&input, deletes, written, lease) {
            Ok(output) => Some(output),
            Err(error) => return (Outcome::Unwritten, Err(error)),
        }
    };
    let (scratch, output, bindings) = match output {
        Some((scratch, output, bindings)) => (Some(scratch), Some(output), bindings),
        None => (None, None, Vec::new()),
    };
    let saved = document.save(SaveOptions {
        expected,
        byte_revision: Some(state.byte_revision),
        commit: output.as_deref().map(|output| {
            Mutation::new(Change::Rewrite {
                source: Source::Path(output),
                imported: false,
                open_only: false,
                destination: None,
            })
        }),
        save_as,
    });
    drop(scratch);
    // S2a: once the working revision holds the edits, a failed publication leaves them there.
    let committed = document.state().current.map(|current| current.id) != expected;
    let unsaved = |bindings: Vec<Binding>| {
        if committed {
            Outcome::Working(bindings)
        } else {
            Outcome::Unwritten
        }
    };
    match saved {
        Ok(SaveResult::Saved {
            kept_original,
            acknowledgment_error,
            ..
        }) => (
            Outcome::Published(bindings),
            Ok(match (kept_original, acknowledgment_error) {
                (Some(kept), _) => Saved::KeptOriginal(kept),
                (None, Some(_)) => Saved::Unacknowledged,
                (None, None) => Saved::Done,
            }),
        ),
        Ok(SaveResult::Conflict { kept_original, .. }) => (
            unsaved(bindings),
            Err(Error::new(
                "conflict",
                match kept_original {
                    Some(kept) => format!(
                        "The file changed in another program; its version was kept as {}. Your edits are still open: use Save As.",
                        kept.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    None => "The file changed in another program. Your edits are still open: use Save As.".to_owned(),
                },
            )),
        ),
        Ok(SaveResult::Stale { .. }) => (
            unsaved(bindings),
            Err(Error::new(
                "revision",
                "The document changed. Your edits are still open.",
            )),
        ),
        Ok(SaveResult::NeedsSaveAs) => (
            unsaved(bindings),
            Err(Error::new(
                "save-as",
                "Choose a new file name to save a copy.",
            )),
        ),
        Err(StoreError::Publication(failure)) if failure.external_write_committed == Some(true) => {
            (Outcome::Published(bindings), Ok(Saved::Unacknowledged))
        }
        Err(error) => (unsaved(bindings), Err(store_error(error))),
    }
}

/// The engine writes the frozen edits onto `input`; the result lives in the returned scratch.
fn write(
    input: &Path,
    deletes: &[Identity],
    written: &[Entity],
    lease: Option<store::lease::ReadLease>,
) -> Result<(Scratch, PathBuf, Vec<Binding>), Error> {
    let mut payload = json!({});
    if !deletes.is_empty() {
        let targets = resolve_targets(input, &deletes.iter().collect::<Vec<_>>())?;
        payload["deletes"] = json!(
            targets
                .iter()
                .map(|t| json!({
                    "pageIndex": t.page_index, "objectNumber": t.object_number,
                    "generationNumber": t.generation_number,
                }))
                .collect::<Vec<_>>()
        );
    }
    for entity in written {
        match entity.kind {
            Kind::TextMarkup => payload["markup"] = json!({"hints": [mutation(entity)]}),
            _ => payload["textBoxes"] = json!([mutation(entity)]),
        }
    }
    let job = json!({"kind": "pdf-operation", "options": {
        "operation": "saveMutations", "payload": payload
    }});
    let scratch = Scratch::create()?;
    let result = engine::run(&[input], &scratch, job)?;
    drop(lease);
    let output = result
        .output
        .ok_or_else(|| Error::new("save", "No edited PDF was produced"))?;
    let bytes = File::open(&output)?.metadata()?.len();
    if bytes == 0 || result.report["bytes"] != bytes || result.report["appended"] != true {
        return Err(Error::new("protocol", "Incomplete PDF save result"));
    }
    // Bind against the new bytes before publication. An unresolved
    // annotation must not advance the save frontier or lose the draft.
    let identities: Vec<Identity> = written
        .iter()
        .map(|entity| Identity {
            name: entity.identity.id.clone(),
            page_index: entity.page_index,
        })
        .collect();
    let targets = resolve_targets(&output, &identities.iter().collect::<Vec<_>>())?;
    let bindings: Vec<Binding> = identities
        .iter()
        .zip(targets)
        .map(|(id, target)| Binding {
            annotation_id: id.name.clone(),
            pdf_ref: format!("{} {} R", target.object_number, target.generation_number),
        })
        .collect();
    Ok((scratch, output, bindings))
}

fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::SignedOriginal => Error::new(
            "signed-original",
            "That file is a signed original. Choose another name; your edits are still open.",
        ),
        StoreError::ReservedTarget(_) => Error::new(
            "reserved-target",
            "The file cannot be saved there. Choose another folder; your edits are still open.",
        ),
        StoreError::Publication(failure) => match failure.external_write_committed {
            Some(false) => Error::new(
                "publication",
                format!(
                    "Nothing was written. Your edits are still open. {}",
                    failure.cause
                ),
            ),
            _ => Error::new(
                "publication",
                format!(
                    "The save may not have completed. Your edits are still open. {}",
                    failure.cause
                ),
            ),
        },
        other => Error::new("store", format!("{other}. Your edits are still open.")),
    }
}

// Reopen by durable /NM on the actual latest copy. Object references can
// change after a saved undo/redo. Never delete by a remembered object number.
fn resolve_targets(source: &Path, identities: &[&Identity]) -> Result<Vec<Target>, Error> {
    if identities.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(Deserialize)]
    struct Chunk {
        entries: Vec<Entry>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        name: Option<String>,
        page_index: u32,
        object_number: u32,
        generation_number: u16,
    }
    let job = json!({"kind": "pdf-operation", "options": {"operation": "annotationNameIndex"}});
    let scratch = Scratch::create()?;
    let result = engine::run(&[source], &scratch, job)?;
    let index = result
        .output
        .ok_or_else(|| Error::new("protocol", "Missing annotation index"))?;
    let mut targets = vec![None; identities.len()];
    let mut lines = BufReader::new(File::open(index)?).lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or_else(|| Error::new("protocol", "Empty annotation index"))?;
    let header: Value = serde_json::from_str(&header).map_err(|e| Error::new("protocol", e))?;
    if header["format"] != "evb-pdf-annotation-name-index" || header["schemaVersion"] != 1 {
        return Err(Error::new("protocol", "Unknown annotation index format"));
    }
    for line in lines {
        let chunk: Chunk = serde_json::from_str(&line?).map_err(|e| Error::new("protocol", e))?;
        for entry in chunk.entries {
            if let Some(i) = identities.iter().position(|id| {
                entry.page_index == id.page_index && entry.name.as_ref() == Some(&id.name)
            }) {
                if targets[i].is_some() || entry.object_number == 0 {
                    return Err(Error::new("revision", "Ambiguous saved annotation"));
                }
                targets[i] = Some(Target {
                    page_index: entry.page_index,
                    object_number: entry.object_number,
                    generation_number: entry.generation_number,
                });
            }
        }
    }
    targets
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Error::new("revision", "Cannot identify the saved annotations"))
}

fn unique_name() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("evb-{:016x}", RandomState::new().hash_one(()))
}
