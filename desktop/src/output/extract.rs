//! Extract only the selected pages from the same revision and edit plan as print.
use super::{
    Source,
    pdf_copy::{PdfCopy, Written},
};
use crate::{
    engine::{self, Error},
    jobs::{Output, Stop},
    pilot_edit::combine::{FileLoss, Lost, file_name, pdf_losses},
    shell::catalog::Strings,
};
use serde_json::json;
use std::{path::PathBuf, time::SystemTime};

/// What document-wide extras stay in an extracted PDF (#3578).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtractOptions {
    pub include_attachments: bool,
    pub include_metadata: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            include_attachments: true,
            include_metadata: true,
        }
    }
}

impl ExtractOptions {
    pub(super) fn requires_extraction(self, count: usize, total: u32) -> bool {
        count != total as usize || self != Self::default()
    }
}

fn failed(error: Error) -> Error {
    Error {
        code: "extract".into(),
        ..error
    }
}

impl Source {
    /// Approves `path` with the file that is there now, but none that came after the chooser `closed`.
    pub fn choose_copy(
        &self,
        closed: SystemTime,
        path: PathBuf,
        strings: &Strings,
    ) -> Result<PdfCopy, Error> {
        PdfCopy::select_since(closed, path, self, strings).map_err(failed)
    }

    /// `stop` ends the engine. The destination then stays as it was, unless the new file was complete.
    pub fn extract(
        &self,
        mut pages: Vec<u32>,
        options: ExtractOptions,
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
        // Whatever step of the preparation the stop reached, it is the same end.
        for page in &mut pages {
            *page += 1;
        }
        let ((output, losses), signature_warning) = self
            .snapshot(stop)
            .and_then(|snapshot| {
                let warning = snapshot.signature_warning(stop)?;
                self.selected(&snapshot, &pages, options, stop)
                    .map(|output| (output, warning))
            })
            .map_err(|error| {
                if stop.stopped() {
                    Error::new("cancelled", "Job stopped")
                } else {
                    error
                }
            })?;
        // From here on the answer counts despite a stop: it may say where a replaced file was kept.
        let mut written = copy
            .write_unless(stop, &output.path, strings)
            .map(|written| Written {
                signature_warning,
                ..written
            })
            .map_err(|error| {
                if error.code == "cancelled" {
                    error
                } else {
                    failed(error)
                }
            })?;
        if let Some(file) = file_name(&written.path) {
            written.losses = losses
                .into_iter()
                .map(|lost| FileLoss {
                    file: file.clone(),
                    lost,
                })
                .collect();
        }
        Ok(written)
    }

    /// A PDF of one-based `pages`, in order and without repeats, in the engine's scratch folder.
    pub(super) fn selected(
        &self,
        snapshot: &super::snapshot::Snapshot,
        pages: &[u32],
        options: ExtractOptions,
        stop: &Stop,
    ) -> Result<(Output, Vec<Lost>), Error> {
        let stopped = || stop.stopped();
        let input = &snapshot.inputs[0];
        if engine::read_page_sizes_cancellable(input, &stopped)?.page_count != self.total {
            return Err(Error::new(
                "revision",
                "The document changed. Nothing was written.",
            ));
        }
        let count = pages.len() as u32;
        let mut job_options = json!({"operation": "extractPages", "pages": pages});
        if !options.include_attachments || !options.include_metadata {
            job_options["payload"] = json!({
                "includeAttachments": options.include_attachments,
                "includeMetadata": options.include_metadata,
            });
        }
        let job = json!({"kind": "pdf-operation", "options": job_options});
        let (output, report) =
            super::run_job(self.owner, vec![input.clone()], job, stop, &mut |_, _| {})?;
        if engine::read_page_sizes_cancellable(&output.path, &stopped)?.page_count != count {
            return Err(Error::new(
                "extract",
                "The new PDF did not reopen as expected",
            ));
        }
        let losses = pdf_losses(&report["data"]).map(|(_, lost)| lost).collect();
        Ok((output, losses))
    }
}
