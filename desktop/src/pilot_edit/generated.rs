//! A document the application made, such as a scan cleanup's output (M21): its bytes become the first
//! revision of a new store directory with no destination. It is unsaved from the start (the bytes are not
//! imported, so no witness ties them to a baseline): closing it asks Save, Discard or Cancel, Save asks for
//! a name, and a crash keeps it for the next start. `name` is where Save As proposes to write it; no file
//! is there.
use super::{Error, PilotEdit, store_error};
use crate::store::directory::{DocumentDirectory, Init, Name, Source};
use std::path::{Path, PathBuf};

impl PilotEdit {
    /// A new unsaved document holding a copy of `bytes`, in this document's store.
    pub fn generated(&self, name: PathBuf, bytes: &Path) -> Result<PilotEdit, Error> {
        let store = self
            .document
            .store
            .clone()
            .ok_or_else(|| Error::new("store", "There is no document store"))?;
        let file = name
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| Error::new("name", "The document has no file name"))?;
        let directory = DocumentDirectory::create(
            &store,
            Name::File(&file),
            None,
            Init::Source {
                source: Source::Path(bytes),
                imported: false,
                open_only: false,
                destination: None,
            },
        )
        .map_err(store_error)?;
        let mut edits = PilotEdit::new(name, Some(store));
        edits.unpublished = directory.snapshot().needs_publication();
        *edits.document.directory.lock().unwrap() = Some(directory);
        Ok(edits)
    }
}
