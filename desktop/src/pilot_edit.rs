//! M08's two creation commands. Keep this session when reopening a saved copy.
//! The field owns its draft until FreeText admission succeeds. FreeText and save run
//! on a worker with exclusive access to the session, never on the UI thread.
use crate::{
    engine::{self, Error, Scratch},
    layout::PageBox,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

mod geometry;
#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq)]
struct Identity {
    name: String,
    page_index: u32,
}

#[derive(Clone)]
struct Command {
    id: Identity,
    created_at: u64,
    edit: Edit,
}

impl Command {
    fn new(page_index: u32, edit: Edit) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            id: Identity {
                name: unique_name(),
                page_index,
            },
            created_at: now.as_millis() as u64,
            edit,
        }
    }

    fn mutation(&self) -> Value {
        let Identity { page_index, name } = &self.id;
        let created = self.created_at;
        match &self.edit {
            Edit::Highlight { bounds, lines, .. } => json!({
                "source": "editor", "appAnnotationId": name, "subtype": "Highlight",
                "pageIndex": page_index, "markerRect": bounds, "markupGeometry": lines,
                "color": "#ffdf40", "opacity": 0.5, "createdAt": created, "modifiedAt": created
            }),
            Edit::FreeText {
                text,
                rect,
                font_size,
                ..
            } => json!({
                "stableKey": name, "pageIndex": page_index, "text": text, "rect": rect,
                "rotation": 0, "fontSize": font_size, "color": [17, 24, 39],
                "createdAt": created, "modifiedAt": created
            }),
        }
    }
}

#[derive(Clone)]
enum Edit {
    Highlight {
        bounds: geometry::Rect,
        lines: Vec<geometry::Rect>,
        quads: Vec<[f64; 8]>,
    },
    FreeText {
        text: String,
        rect: [f64; 4],
        font_size: f64,
        appearance: Option<Arc<Appearance>>,
    },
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

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    page_index: u32,
    object_number: u32,
    generation_number: u16,
}

impl Target {
    fn reference(self) -> String {
        match self.generation_number {
            0 => format!("{}R", self.object_number),
            generation => format!("{}R{generation}", self.object_number),
        }
    }
}

#[derive(Clone)]
struct Saved {
    id: Identity,
    target: Target,
}

#[derive(Clone)]
pub struct PilotEdit {
    source: PathBuf,
    commands: Vec<Command>,
    cursor: usize,
    // Independent of the redo tail: a new edit after undo may discard a
    // command whose annotation still needs deleting from the saved PDF.
    saved: Vec<Saved>,
}

impl PilotEdit {
    pub fn new(source: PathBuf) -> Self {
        Self {
            source,
            commands: Vec::new(),
            cursor: 0,
            saved: Vec::new(),
        }
    }

    /// Zero-based page. Quads are in PDF user space, TL TR BL BR.
    pub fn highlight(
        &mut self,
        page_index: u32,
        page: PageBox,
        quads: &[[f64; 8]],
    ) -> Result<(), Error> {
        let (bounds, lines) = geometry::markers(page, quads)?;
        self.push(Command::new(
            page_index,
            Edit::Highlight {
                bounds,
                lines,
                quads: quads.to_vec(),
            },
        ))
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
        let mut command = Command::new(
            page_index,
            Edit::FreeText {
                text: draft.to_owned(),
                rect,
                font_size,
                appearance: None,
            },
        );
        // Ask the same portable font shaper that will write the annotation.
        // Its one-page preview PDF can also be used in a display edit slice.
        let job = json!({"kind": "pdf-operation", "options": {
            "operation": "textBoxAppearance", "payload": {
                "page": {"view": page.view_box, "rotation": page.rotation, "userUnit": page.user_unit},
                "textBoxes": [{"textBox": command.mutation()}]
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
        let bytes = fs::read(preview)?;
        let document = base64::engine::general_purpose::STANDARD.encode(&bytes);
        if let Edit::FreeText { appearance, .. } = &mut command.edit {
            *appearance = Some(Arc::new(Appearance {
                digest: Sha256::digest(document.as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                document,
            }));
        }
        self.push(command)?;
        Ok(bytes)
    }

    fn push(&mut self, command: Command) -> Result<(), Error> {
        if self.commands[..self.cursor]
            .iter()
            .any(|c| std::mem::discriminant(&c.edit) == std::mem::discriminant(&command.edit))
        {
            return Err(Error::new(
                "pilot-limit",
                "The pilot supports one highlight and one FreeText note",
            ));
        }
        self.commands.truncate(self.cursor);
        self.commands.push(command);
        self.cursor += 1;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor < self.commands.len()
    }

    pub fn undo(&mut self) -> bool {
        if !self.can_undo() {
            return false;
        }
        self.cursor -= 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        self.cursor += 1;
        true
    }

    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn dirty(&self) -> bool {
        self.commands[..self.cursor]
            .iter()
            .map(|c| &c.id)
            .ne(self.saved.iter().map(|s| &s.id))
    }

    fn pending(&self) -> impl Iterator<Item = &Command> {
        self.commands[..self.cursor]
            .iter()
            .filter(|c| !self.saved.iter().any(|s| s.id == c.id))
    }

    pub fn highlight_overlay(&self) -> Option<(usize, &[[f64; 8]])> {
        self.pending().find_map(|command| match &command.edit {
            Edit::Highlight { quads, .. } => {
                Some((command.id.page_index as usize + 1, quads.as_slice()))
            }
            _ => None,
        })
    }

    pub fn note(&self) -> Option<Note> {
        self.commands[..self.cursor]
            .iter()
            .find_map(|command| match &command.edit {
                Edit::FreeText { text, rect, .. } => Some(Note {
                    name: command.id.name.clone(),
                    page: command.id.page_index as usize + 1,
                    rect: *rect,
                    text: text.clone(),
                }),
                _ => None,
            })
    }

    /// Saved notes are read back from the opened PDF. Only overlay the
    /// difference between that revision and the current undo position.
    pub fn note_edits(&self) -> NoteEdits {
        let added = self
            .note()
            .filter(|note| !self.saved.iter().any(|saved| saved.id.name == note.name));
        let removed = self
            .saved
            .iter()
            .filter(|saved| {
                !self.commands[..self.cursor]
                    .iter()
                    .any(|c| c.id == saved.id)
            })
            .map(|saved| (saved.id.page_index as usize + 1, saved.target.reference()))
            .collect();
        NoteEdits { added, removed }
    }

    /// Only the page that owns an annotation may receive its edit slice.
    /// The view engine resolves saved objects against this open revision.
    pub fn displays(&self) -> impl Iterator<Item = (u32, Value)> + '_ {
        self.saved
            .iter()
            .map(|s| &s.id)
            .chain(self.pending().map(|c| &c.id))
            .map(|id| id.page_index + 1)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|page| self.display(page).map(|slice| (page, slice)))
    }

    pub fn appearance(&self) -> Option<(&str, &str)> {
        self.pending().find_map(|command| match &command.edit {
            Edit::FreeText {
                appearance: Some(pdf),
                ..
            } => Some((pdf.digest.as_str(), pdf.document.as_str())),
            _ => None,
        })
    }

    /// The saved annotation is generated from its text, independently of
    /// the display PDF. Keep the command and its history on a preview failure.
    pub fn discard_preview(&mut self, rejected: &str) -> bool {
        for command in &mut self.commands[..self.cursor] {
            if let Edit::FreeText { appearance, .. } = &mut command.edit
                && appearance
                    .as_ref()
                    .is_some_and(|pdf| pdf.digest == rejected)
            {
                *appearance = None;
                return true;
            }
        }
        false
    }

    fn display(&self, page: u32) -> Option<Value> {
        let on_page = |id: &Identity| id.page_index + 1 == page;
        let mut entries = Vec::new();
        for saved in &self.saved {
            if on_page(&saved.id)
                && !self.commands[..self.cursor]
                    .iter()
                    .any(|c| c.id == saved.id)
            {
                entries.push(json!({"action":"delete", "id":saved.target.reference()}));
            }
        }
        let mut documents = Vec::new();
        for command in self.pending().filter(|c| on_page(&c.id)) {
            if let Edit::FreeText {
                appearance: Some(pdf),
                ..
            } = &command.edit
            {
                documents.push(format!("sha256:{}", pdf.digest));
                entries.push(json!({"action":"append", "id":command.id.name,
                    "appearanceDocument":0, "appearanceIndex":0}));
            }
        }
        (!entries.is_empty()).then(|| {
            json!({"intent":"display",
            "edits":{"documents":documents,"entries":entries}})
        })
    }

    /// Publish to a fresh name. A failed job or publication leaves the same
    /// commands pending against the same input. Never rewrite an earlier file.
    pub fn save_copy(&mut self, destination: &Path, revision: &str) -> Result<(), Error> {
        let check_source = || {
            if engine::file_revision(&self.source)? != revision {
                return Err(Error::new(
                    "revision",
                    "The source changed. Your edits are still open.",
                ));
            }
            Ok(())
        };
        check_source()?;
        let active = &self.commands[..self.cursor];
        let next: Vec<_> = active.iter().map(|c| c.id.clone()).collect();
        if !self.dirty() {
            return Err(Error::new(
                "unchanged",
                "There are no pending edits to save",
            ));
        }
        let removed: Vec<_> = self
            .saved
            .iter()
            .map(|s| &s.id)
            .filter(|id| !next.contains(id))
            .collect();
        let mut payload = json!({});
        if !removed.is_empty() {
            payload["deletes"] = json!(resolve_targets(&self.source, &removed)?);
        }
        for command in self.pending() {
            match command.edit {
                Edit::Highlight { .. } => {
                    payload["markup"] = json!({"hints": [command.mutation()]})
                }
                Edit::FreeText { .. } => payload["textBoxes"] = json!([command.mutation()]),
            }
        }
        let job = json!({"kind": "pdf-operation", "options": {
            "operation": "saveMutations", "payload": payload
        }});
        let scratch = Scratch::create()?;
        let result = engine::run(&[&self.source], &scratch, job)?;
        let output = result
            .output
            .ok_or_else(|| Error::new("save", "No edited PDF was produced"))?;
        let mut file = File::open(&output)?;
        let bytes = file.metadata()?.len();
        if bytes == 0 || result.report["bytes"] != bytes || result.report["appended"] != true {
            return Err(Error::new("protocol", "Incomplete PDF save result"));
        }
        // Bind against the new bytes before publication. An unresolved
        // annotation must not advance the save frontier or lose the draft.
        let targets = resolve_targets(&output, &next.iter().collect::<Vec<_>>())?;
        check_source()?;
        publish(destination, &mut file, bytes)?;
        self.source = destination.to_owned();
        self.saved = next
            .into_iter()
            .zip(targets)
            .map(|(id, target)| Saved { id, target })
            .collect();
        Ok(())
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

// A same-directory hard link publishes the complete file only if the name
// is free, including when a symlink or another spelling aliases the source.
fn publish(destination: &Path, source: &mut File, bytes: u64) -> Result<(), Error> {
    let stage = destination.with_file_name(format!(".{}.tmp", unique_name()));
    let mut file = File::create_new(&stage)?;
    let result = io::copy(source, &mut file).and_then(|written| {
        if written != bytes {
            return Err(io::Error::other("Incomplete PDF copy"));
        }
        file.sync_all()
    });
    drop(file);
    let result = result.and_then(|()| fs::hard_link(&stage, destination));
    let _ = fs::remove_file(stage);
    Ok(result?)
}
