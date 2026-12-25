//! Extract only the selected pages from the same revision and edit plan as print.
use super::{Source, pdf_copy::PdfCopy};
use crate::{
    engine::{self, Error},
    jobs::Stop,
    shell::catalog::Strings,
};
use serde_json::json;
use std::path::PathBuf;

impl Source {
    pub fn extract(
        &self,
        mut pages: Vec<u32>,
        path: PathBuf,
        stop: &Stop,
        strings: &Strings,
    ) -> Result<PathBuf, Error> {
        pages.sort_unstable();
        if self.components.is_some()
            || pages.is_empty()
            || pages.last() >= Some(&self.total)
            || pages.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(Error::new("extract", "Invalid pages"));
        }
        let failed = |error: Error| Error::new("extract", error.message);
        let copy =
            PdfCopy::select(path, &self.protected(), self.store.root(), strings).map_err(failed)?;
        let output = (|| {
            let snapshot = self.snapshot(stop)?;
            let input = &snapshot.inputs[0];
            if engine::read_page_sizes(input)?.page_count != self.total {
                return Err(Error::new(
                    "revision",
                    "The document changed. Nothing was written.",
                ));
            }
            let count = pages.len() as u32;
            let pages: Vec<_> = pages.into_iter().map(|i| i + 1).collect();
            let job = json!({"kind": "pdf-operation",
            "options": {"operation": "extractPages", "pages": pages}});
            let (output, _) =
                super::run_job(self.owner, vec![input.clone()], job, stop, &mut |_, _| {})?;
            if engine::read_page_sizes(&output.path)?.page_count != count {
                return Err(Error::new(
                    "extract",
                    "The new PDF did not reopen as expected",
                ));
            }
            Ok(output)
        })()
        .map_err(|error: Error| match stop.stopped() {
            true => Error::new("cancelled", "Job stopped"),
            false => error,
        })?;
        copy.write(&output.path, stop, strings)
            .map_err(|error| match error.code.as_str() {
                "cancelled" => error,
                _ => failed(error),
            })
    }
}
