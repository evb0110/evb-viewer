//! M08's two creation commands. Keep this session when reopening a saved copy.
//! The field owns its draft until FreeText admission succeeds. FreeText and save run
//! on a worker with exclusive access to the session, never on the UI thread.
use crate::{
    engine::{self, Error, Scratch},
    layout::PageBox,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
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
            Edit::Highlight { bounds, lines } => json!({
                "source": "editor", "appAnnotationId": name, "subtype": "Highlight",
                "pageIndex": page_index, "markerRect": bounds, "markupGeometry": lines,
                "color": "#ffdf40", "opacity": 0.5, "createdAt": created, "modifiedAt": created
            }),
            Edit::FreeText {
                text,
                rect,
                font_size,
            } => json!({
                "stableKey": name, "pageIndex": page_index, "text": text, "rect": rect,
                "rotation": 0, "fontSize": font_size, "color": [17, 24, 39],
                "createdAt": created, "modifiedAt": created
            }),
        }
    }
}

enum Edit {
    Highlight {
        bounds: geometry::Rect,
        lines: Vec<geometry::Rect>,
    },
    FreeText {
        text: String,
        rect: [f64; 4],
        font_size: f64,
    },
}

pub struct PilotEdit {
    source: PathBuf,
    commands: Vec<Command>,
    cursor: usize,
    // Independent of the redo tail: a new edit after undo may discard a
    // command whose annotation still needs deleting from the saved PDF.
    saved: Vec<Identity>,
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
        self.push(Command::new(page_index, Edit::Highlight { bounds, lines }))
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
        let command = Command::new(
            page_index,
            Edit::FreeText {
                text: draft.to_owned(),
                rect,
                font_size,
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

    pub fn undo(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.cursor == self.commands.len() {
            return false;
        }
        self.cursor += 1;
        true
    }

    /// Publish to a fresh name. A failed job or publication leaves the same
    /// commands pending against the same input. Never rewrite an earlier file.
    pub fn save_copy(&mut self, destination: &Path) -> Result<(), Error> {
        let active = &self.commands[..self.cursor];
        let next: Vec<_> = active.iter().map(|c| c.id.clone()).collect();
        if self.saved == next {
            return Err(Error::new(
                "unchanged",
                "There are no pending edits to save",
            ));
        }
        let removed: Vec<_> = self.saved.iter().filter(|id| !next.contains(id)).collect();
        let mut payload = json!({});
        if !removed.is_empty() {
            payload["deletes"] = delete_targets(&self.source, &removed)?;
        }
        for command in active.iter().filter(|c| !self.saved.contains(&c.id)) {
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
        let mut file = File::open(output)?;
        let bytes = file.metadata()?.len();
        if bytes == 0 || result.report["bytes"] != bytes || result.report["appended"] != true {
            return Err(Error::new("protocol", "Incomplete PDF save result"));
        }
        publish(destination, &mut file, bytes)?;
        self.source = destination.to_owned();
        self.saved = next;
        Ok(())
    }
}

// Reopen by durable /NM on the actual latest copy. Object references can
// change after a saved undo/redo. Never delete by a remembered object number.
fn delete_targets(source: &Path, removed: &[&Identity]) -> Result<Value, Error> {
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
    let mut targets = vec![None; removed.len()];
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
            if let Some(i) = removed.iter().position(|id| {
                entry.page_index == id.page_index && entry.name.as_ref() == Some(&id.name)
            }) {
                if targets[i].is_some() || entry.object_number == 0 {
                    return Err(Error::new("revision", "Ambiguous saved annotation"));
                }
                targets[i] = Some(
                    json!({"pageIndex": entry.page_index, "objectNumber": entry.object_number, "generationNumber": entry.generation_number}),
                );
            }
        }
    }
    targets
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
        .ok_or_else(|| Error::new("revision", "Cannot identify the saved annotations to undo"))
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
