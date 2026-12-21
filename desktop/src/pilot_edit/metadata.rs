//! Page labels, bookmarks and the opening page as the document's history holds them (M18, section
//! 9.2), read from the bytes with their annotations and written by the same Save.
use super::{Error, PilotEdit};
use crate::{
    engine::{self, Scratch},
    history::metadata::Metadata,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

/// The engine's catalog read of the `total`-page PDF at `path`; runs the engine, so call it on a worker.
pub(super) fn read(path: &Path, total: u32) -> Result<Metadata, Error> {
    let scratch = Scratch::create()?;
    let job = json!({"kind": "pdf-operation", "options": {"operation": "readCatalog"}});
    let report = engine::run(&[path], &scratch, job)?.report;
    match &report["data"] {
        Value::Object(_) => Ok(Metadata::from_catalog(&report["data"], total)),
        _ => Err(Error::new("protocol", "Malformed catalog read")),
    }
}

impl PilotEdit {
    /// Reads the metadata of the bytes at `path`; runs the engine, so call it on a worker.
    pub fn read_metadata(path: &Path) -> Result<Metadata, Error> {
        let total = engine::read_page_sizes(path)?.page_count;
        read(path, total)
    }

    /// Takes the metadata read of the bytes the views show, beside `import` of their annotations.
    pub fn import_metadata(&mut self, read: Metadata) {
        self.history.read_metadata(read, self.unpublished);
        self.generation += 1;
    }

    /// The labels, bookmarks and opening page the views show.
    pub fn metadata(&self) -> &Metadata {
        self.history.metadata().current()
    }

    /// Makes `next` the metadata as one undoable edit; false when nothing changes.
    pub fn set_metadata(&mut self, next: Metadata) -> Result<bool, Error> {
        if !self.editable() {
            return Err(Error::new("busy", "The document cannot be edited now"));
        }
        let changed = self.history.set_metadata(next);
        self.generation += u64::from(changed);
        Ok(changed)
    }

    /// Whether the labels the views show differ from the saved file's.
    pub fn labels_dirty(&self) -> bool {
        self.history.metadata().labels_dirty()
    }

    pub fn bookmarks_dirty(&self) -> bool {
        self.history.metadata().bookmarks_dirty()
    }

    pub fn opening_dirty(&self) -> bool {
        self.history.metadata().opening_dirty()
    }

    /// The title a bookmark without one is written with.
    pub fn set_untitled(&mut self, untitled: &str) {
        self.untitled = Arc::from(untitled);
    }
}
