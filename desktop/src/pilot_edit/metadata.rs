//! Page labels, bookmarks and the opening page as the document's history holds them (M18, section
//! 9.2), read from the bytes with their annotations and written by the same Save.
use super::{Error, PilotEdit};
use crate::{
    engine::{self, Scratch},
    history::metadata::Metadata,
    jobs::Stop,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

/// The engine's catalog read of the `total`-page PDF at `path`; runs the engine, so call it on a worker.
#[cfg(test)]
pub(super) fn read(path: &Path, total: u32) -> Result<Metadata, Error> {
    read_cancellable(path, total, &Stop::default()).map(|(metadata, _)| metadata)
}

pub(super) fn read_cancellable(
    path: &Path,
    total: u32,
    stop: &Stop,
) -> Result<(Metadata, Option<bool>), Error> {
    let scratch = Scratch::create()?;
    let stopped = || stop.stopped();
    let report =
        engine::run_cancellable(&[path], &scratch, catalog_job(), &stopped, |_, _| {})?.report;
    Ok((
        from_report(&report, total)?,
        report["data"]["isSigned"].as_bool(),
    ))
}

pub(super) fn catalog_job() -> Value {
    json!({"kind": "pdf-operation", "options": {"operation": "readCatalog"}})
}

pub(super) fn from_report(report: &Value, total: u32) -> Result<Metadata, Error> {
    match &report["data"] {
        Value::Object(_) => Ok(Metadata::from_catalog(&report["data"], total)),
        _ => Err(Error::new("protocol", "Malformed catalog read")),
    }
}

impl PilotEdit {
    /// Takes the metadata read of the bytes the views show, beside `import` of their annotations.
    pub fn import_metadata(&mut self, read: Metadata) {
        Arc::make_mut(&mut self.history).read_metadata(read, self.unpublished);
        self.content_kept();
    }

    /// The labels, bookmarks and opening page the views show.
    pub fn metadata(&self) -> &Metadata {
        self.history.metadata().current()
    }

    pub(crate) fn metadata_snapshot(&self) -> Arc<Metadata> {
        self.history.metadata().frozen()
    }

    /// Whether recovered labels, bookmarks or an opening page still wait for a read of the PDF that
    /// holds them. No Save writes them until then.
    pub fn metadata_waits(&self) -> bool {
        self.history.metadata().waiting().is_some()
    }

    /// Whether those recovered parts are all this document has unsaved.
    pub fn only_metadata_waits(&self) -> bool {
        !self.unpublished && !self.unplaced() && self.history.only_metadata_waits()
    }

    /// What a crash left unsaved, as `recover` puts it before the read.
    #[cfg(test)]
    pub(crate) fn recover_metadata_for_test(&mut self, parts: crate::history::metadata::Recovered) {
        Arc::make_mut(&mut self.history).recover_metadata(parts);
    }

    /// Makes `next` the metadata as one undoable edit; false when nothing changes.
    pub fn set_metadata(&mut self, next: Metadata) -> Result<bool, Error> {
        if !self.editable() {
            return Err(Error::new("busy", "The document cannot be edited now")
                .with_reason(crate::engine::UserReason::DocumentNotEditable));
        }
        if !self.history.metadata().bookmark_target_allowed(&next) {
            return Err(Error::new(
                "bookmark-depth",
                format!(
                    "Bookmark edits require no more than {} levels",
                    crate::history::metadata::MAX_BOOKMARK_DEPTH
                ),
            )
            .with_reason(crate::engine::UserReason::BookmarkDepth(
                crate::history::metadata::MAX_BOOKMARK_DEPTH,
            )));
        }
        let changed = Arc::make_mut(&mut self.history).set_metadata(next);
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
