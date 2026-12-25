//! Extract only the selected pages from the same revision and edit plan as print.
use super::{
    Source,
    pdf_copy::{PdfCopy, Written},
};
use crate::{
    engine::{self, Error},
    jobs::Stop,
    shell::catalog::Strings,
};
use serde_json::json;
use std::path::PathBuf;

fn failed(error: Error) -> Error {
    Error::new("extract", error.message)
}

impl Source {
    /// Approves `path` with the file that is there now. Call it when the chooser closes.
    pub fn choose_copy(&self, path: PathBuf, strings: &Strings) -> Result<PdfCopy, Error> {
        PdfCopy::select(path, &self.protected(), self.store.root(), strings).map_err(failed)
    }

    /// `stop` ends the engine. The destination then stays as it was, unless the new file was complete.
    pub fn extract(
        &self,
        mut pages: Vec<u32>,
        copy: PdfCopy,
        strings: &Strings,
        stop: &Stop,
    ) -> Result<Written, Error> {
        pages.sort_unstable();
        if self.components.is_some()
            || pages.is_empty()
            || pages.last() >= Some(&self.total)
            || pages.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(Error::new("extract", "Invalid pages"));
        }
        let snapshot = self.snapshot(stop)?;
        let stopped = || stop.stopped();
        let input = &snapshot.inputs[0];
        if engine::read_page_sizes_cancellable(input, &stopped)?.page_count != self.total {
            return Err(Error::new(
                "revision",
                "The document changed. Nothing was written.",
            ));
        }
        let scratch = engine::Scratch::create()?;
        let count = pages.len() as u32;
        let pages: Vec<_> = pages.into_iter().map(|i| i + 1).collect();
        let job = json!({"kind": "pdf-operation",
            "options": {"operation": "extractPages", "pages": pages}});
        let output = engine::run_cancellable(&[input], &scratch, job, &stopped, |_, _| {})?
            .output
            .ok_or_else(|| Error::new("extract", "No PDF was produced"))?;
        if engine::read_page_sizes_cancellable(&output, &stopped)?.page_count != count {
            return Err(Error::new(
                "extract",
                "The new PDF did not reopen as expected",
            ));
        }
        copy.write_unless(stop, &output, strings).map_err(failed)
    }
}
