//! M08's two creation commands on M13's semantic history. Keep this session when reopening a saved copy.
//! The field owns its draft until FreeText admission succeeds. FreeText and save run on a worker with
//! exclusive access to the session, never on the UI thread. Save publishes through the document store.
use crate::{
    engine::{self, Error, Scratch},
    history::{
        annotations::{Binding, Entity, Identity as EntityIdentity, Kind},
        document::{DocumentHistory, Settled},
        plan::Operation,
    },
    layout::PageBox,
    store::{
        self, Store, StoreError,
        directory::{
            Change, DocumentDirectory, Init, Mutation, Name, SaveOptions, SaveResult, Source,
        },
    },
};
use base64::Engine as _;
use serde::Deserialize;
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

#[derive(Clone)]
pub struct PilotEdit {
    /// The file as opened, until the first Save gives the document its store directory.
    source: PathBuf,
    /// One directory per document, behind a lock: every call on it takes `&mut`.
    document: Option<Arc<Mutex<DocumentDirectory>>>,
    history: DocumentHistory,
    /// Display previews of FreeText notes by annotation id; the saved note is generated from its text.
    appearances: HashMap<String, Arc<Appearance>>,
}

impl PilotEdit {
    pub fn new(source: PathBuf) -> Self {
        Self {
            source,
            document: None,
            history: DocumentHistory::default(),
            appearances: HashMap::new(),
        }
    }

    /// Where the document's bytes are published: the store's destination once it has one.
    pub fn source(&self) -> PathBuf {
        self.document
            .as_ref()
            .and_then(|document| document.lock().unwrap().state().destination)
            .map_or_else(|| self.source.clone(), PathBuf::from)
    }

    /// The working revision, leased for a view, while it holds edits its destination lacks: after a
    /// refused publication. The view then shows what the next Save would publish.
    pub fn working(&self) -> Option<store::lease::ReadLease> {
        let document = self.document.as_ref()?.lock().unwrap();
        let state = document.state();
        (state.dirty && state.current.is_some())
            .then(|| document.lease_current())
            .flatten()
    }

    /// The first Save creates the document's directory from the file as opened, after checking that the
    /// file still has the revision the view read.
    fn directory(&mut self, revision: &str) -> Result<Arc<Mutex<DocumentDirectory>>, Error> {
        if let Some(document) = &self.document {
            return Ok(document.clone());
        }
        if engine::file_revision(&self.source)? != revision {
            return Err(Error::new(
                "revision",
                "The source changed. Your edits are still open.",
            ));
        }
        let root = store::native_root()?;
        let store = Store::open(&root).map_err(store_error)?;
        let name = self
            .source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        let document = DocumentDirectory::create(
            &store,
            Name::File(&name),
            None,
            Init::Destination(&self.source),
        )
        .map_err(store_error)?;
        let document = Arc::new(Mutex::new(document));
        self.document = Some(document.clone());
        Ok(document)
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

    /// A committed field value, never preedit. Borrow the draft so a refusal
    /// cannot consume it. Rect is [left, bottom, right, top] in PDF user space.
    pub fn free_text(
        &mut self,
        page_index: u32,
        page: PageBox,
        rect: [f64; 4],
        font_size: f64,
        draft: &str,
    ) -> Result<Vec<u8>, Error> {
        if draft.trim().is_empty() {
            return Err(Error::new("free-text", "Enter text for this FreeText note"));
        }
        let note = entity(
            Kind::TextBox,
            page_index,
            json!({ "text": draft, "rect": rect, "fontSize": font_size }),
        );
        self.admit(&note)?;
        // Ask the same portable font shaper that will write the annotation.
        // Its one-page preview PDF can also be used in a display edit slice.
        let job = json!({"kind": "pdf-operation", "options": {
            "operation": "textBoxAppearance", "payload": {
                "page": {"view": page.view_box, "rotation": page.rotation, "userUnit": page.user_unit},
                "textBoxes": [{"textBox": mutation(&note)}]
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
        self.appearances.insert(
            note.identity.id.clone(),
            Arc::new(Appearance { digest, document }),
        );
        self.push(note)?;
        Ok(bytes)
    }

    fn live(&self) -> impl Iterator<Item = &Entity> {
        self.history
            .annotations()
            .list()
            .filter(|entity| !entity.deleted)
    }

    fn admit(&self, entity: &Entity) -> Result<(), Error> {
        if self.live().any(|live| live.kind == entity.kind) {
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
            .map_err(|error| Error::new("history", error))
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self) -> bool {
        self.history.undo()
    }

    pub fn redo(&mut self) -> bool {
        self.history.redo()
    }

    pub fn dirty(&self) -> bool {
        self.history.dirty()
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

    pub fn appearance(&self) -> Option<(&str, &str)> {
        self.pending_appearance()
            .map(|(_, pdf)| (pdf.digest.as_str(), pdf.document.as_str()))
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

    /// Save As `destination` through the store. The engine writes the frozen edits onto the document's
    /// current bytes; the store commits them as the working revision (S2a) and publishes. Edits made
    /// after the frontier, and edits a refused publication left in the working revision, stay unsaved.
    pub fn save(&mut self, save_as: Option<&Path>, revision: &str) -> Result<Saved, Error> {
        if !self.dirty() {
            return Err(Error::new(
                "unchanged",
                "There are no pending edits to save",
            ));
        }
        let document = self.directory(revision)?;
        let mut document = document.lock().unwrap();
        let state = document.state();
        let expected = state.current.as_ref().map(|current| current.id);
        let token = format!("{}:{}", expected.unwrap_or(0), state.byte_revision);
        let lease = document.lease_current();
        let input = match (&lease, &state.destination) {
            (Some(lease), _) => lease.path.clone(),
            (None, Some(destination)) => PathBuf::from(destination),
            (None, None) => return Err(Error::new("save", "The document has no bytes to edit")),
        };
        let save = self.history.begin_save(Some(token));
        let annotations = self.history.annotations();
        let identity = |id: &str| {
            let entity = annotations.get(id)?;
            Some(Identity {
                name: id.to_owned(),
                page_index: entity.page_index,
            })
        };
        let mut deletes = Vec::new();
        let mut written = Vec::new();
        for step in &save.plan.steps {
            let Some(id) = identity(&step.annotation_id) else {
                continue;
            };
            match step.operation {
                Operation::DeleteAnnotation => deletes.push(id),
                Operation::WriteTextMarkup | Operation::WriteFreeTextContents => written.push(id),
                _ => {}
            }
        }
        // After a refused publication the working revision already holds every edit: publish it as it is.
        let output = if deletes.is_empty() && written.is_empty() {
            drop(lease);
            None
        } else {
            Some(self.write(&input, &deletes, &written, lease)?)
        };
        let (scratch, output, bindings) = match output {
            Some((scratch, output, bindings)) => (Some(scratch), Some(output), bindings),
            None => (None, None, Vec::new()),
        };
        let outcome = document.save(SaveOptions {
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
        let unsaved = if committed {
            Settled::Working(&bindings)
        } else {
            Settled::Unwritten
        };
        let (settled, result) = match outcome {
            Ok(SaveResult::Saved {
                kept_original,
                acknowledgment_error,
                ..
            }) => (
                Settled::Published(&bindings),
                Ok(match (kept_original, acknowledgment_error) {
                    (Some(kept), _) => Saved::KeptOriginal(kept),
                    (None, Some(_)) => Saved::Unacknowledged,
                    (None, None) => Saved::Done,
                }),
            ),
            Ok(SaveResult::Conflict { kept_original, .. }) => (
                unsaved,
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
                unsaved,
                Err(Error::new(
                    "revision",
                    "The document changed. Your edits are still open.",
                )),
            ),
            Ok(SaveResult::NeedsSaveAs) => (
                unsaved,
                Err(Error::new(
                    "save-as",
                    "Choose a new file name to save a copy.",
                )),
            ),
            Err(StoreError::Publication(failure))
                if failure.external_write_committed == Some(true) =>
            {
                (Settled::Published(&bindings), Ok(Saved::Unacknowledged))
            }
            Err(error) => (unsaved, Err(store_error(error))),
        };
        self.history
            .settle(save, settled)
            .map_err(|error| Error::new("history", error))?;
        result
    }
}

impl PilotEdit {
    /// The engine writes the frozen edits onto `input`; the result lives in the returned scratch.
    fn write(
        &self,
        input: &Path,
        deletes: &[Identity],
        written: &[Identity],
        lease: Option<store::lease::ReadLease>,
    ) -> Result<(Scratch, PathBuf, Vec<Binding>), Error> {
        let annotations = self.history.annotations();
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
        for id in written {
            let entity = annotations.get(&id.name).unwrap();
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
        let targets = resolve_targets(&output, &written.iter().collect::<Vec<_>>())?;
        let bindings: Vec<Binding> = written
            .iter()
            .zip(targets)
            .map(|(id, target)| Binding {
                annotation_id: id.name.clone(),
                pdf_ref: format!("{} {} R", target.object_number, target.generation_number),
            })
            .collect();
        Ok((scratch, output, bindings))
    }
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
