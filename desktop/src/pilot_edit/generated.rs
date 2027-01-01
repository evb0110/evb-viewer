//! A document the application made, such as a scan cleanup's output (M21): its bytes become the first
//! revision of a new store directory with no destination. It is unsaved from the start (the bytes are not
//! imported, so no witness ties them to a baseline): closing it asks Save, Discard or Cancel, Save asks for
//! a name, and a crash keeps it for the next start. `name` is where Save As proposes to write it; no file
//! is there.
use super::{Error, PilotEdit};
use std::path::PathBuf;

impl PilotEdit {
    /// A new unsaved document holding a copy of `bytes`, in this document's store.
    #[cfg(test)]
    pub fn generated(&self, name: PathBuf, bytes: &std::path::Path) -> Result<PilotEdit, Error> {
        Self::generated_in(self.document.store()?, name, bytes)
    }

    pub fn adopt_scan(
        &self,
        name: PathBuf,
        output: &crate::jobs::Output,
        id: String,
    ) -> Result<PilotEdit, Error> {
        Self::adopt_result(self.document.store()?, name, output, id)
    }

    pub fn adopt_result(
        store: &crate::store::Store,
        name: PathBuf,
        output: &crate::jobs::Output,
        id: String,
    ) -> Result<PilotEdit, Error> {
        let Some(dir) = output.result_dir() else {
            return Self::generated_as(store, name, &output.path, None);
        };
        let made = Self::generated_as(store, name, &output.path, Some(id.clone()))?;
        crate::jobs::checkpoint::waiting::consume(dir, store, &id)
            .map_err(|e| Error::new("store", e.to_string()))?;
        Ok(made)
    }
}
