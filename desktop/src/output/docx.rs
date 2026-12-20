//! A05. Read every catalog window from a single checked PDF. Apply the reviewed
//! text by page digest and stream Word XML into the guarded export destination.
use super::{
    Source,
    publication::{Destination, Failure},
    snapshot,
};
use crate::{
    jobs::Stop,
    ocr::{
        catalog::{self, Read},
        docx::{self, DocxPage},
        review::{self, Draft, Page},
    },
    shell::catalog::Strings,
    store::{drill, fsio},
};
use std::{
    collections::HashMap,
    io::{self, BufWriter},
    path::Path,
};

const WINDOW: u32 = 64;

pub struct Request {
    pub source: Source,
    pub reviewed: HashMap<String, Draft>,
    pub fallback_rtl: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Saved { unavailable: Vec<u32> },
    NoText,
    Cancelled,
}

pub(super) fn supported(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("docx"))
}

fn to_docx(page: &Page, reviewed: &HashMap<String, Draft>) -> DocxPage {
    match reviewed.get(&page.digest).filter(|draft| draft.changed()) {
        Some(draft) => review::reviewed_page(page, &draft.paragraphs),
        None => DocxPage {
            text: page.text.trim().to_owned(),
            layout: page.layout.clone(),
            number: Some(page.number),
            directions: Default::default(),
        },
    }
}

impl Request {
    pub fn run(
        &self,
        path: &Path,
        stop: &Stop,
        strings: &Strings,
        progress: &dyn Fn(u32, u32),
    ) -> Result<Outcome, String> {
        match self.export(path, stop, progress) {
            Ok(outcome) => Ok(outcome),
            Err(Failure::Failed(_)) if stop.stopped() => Ok(Outcome::Cancelled),
            Err(failure) => Err(failure.notice(strings)),
        }
    }

    fn export(
        &self,
        path: &Path,
        stop: &Stop,
        progress: &dyn Fn(u32, u32),
    ) -> Result<Outcome, Failure> {
        if !supported(path) || self.source.components.is_some() {
            return Err(fsio::invalid("Expected a PDF source and a DOCX destination").into());
        }
        let store = self.source.store.root();
        let destination = Destination::select(path, &self.source.protected(), store)?;
        let snapshot = self
            .source
            .snapshot(stop)
            .map_err(|error| io::Error::other(error.message))?;
        let mut unavailable = Vec::new();
        let mut window_start = 1;
        let mut queued: std::collections::VecDeque<DocxPage> = Default::default();
        // The first page with text decides whether there is a document to write at all.
        let mut next_page = |unavailable: &mut Vec<u32>| -> io::Result<Option<DocxPage>> {
            loop {
                if let Some(page) = queued.pop_front() {
                    return Ok(Some(page));
                }
                if window_start > self.source.total || stop.stopped() {
                    return Ok(None);
                }
                let last = (window_start + WINDOW - 1).min(self.source.total);
                let numbers: Vec<u32> = (window_start..=last).collect();
                let read = catalog::read_pages(&snapshot.inputs[0], &numbers).map_err(|error| {
                    io::Error::other(format!("{}: {}", error.code, error.message))
                })?;
                for (number, page) in read {
                    snapshot::check(stop)?;
                    drill::delay_at("docx-page");
                    match page {
                        Read::Page(page) => {
                            let docx = to_docx(&page, &self.reviewed);
                            if !docx.text.trim().is_empty() {
                                queued.push_back(docx);
                            }
                        }
                        Read::Unavailable => {
                            if unavailable.len() <= 5 {
                                unavailable.push(number);
                            }
                        }
                        Read::Empty => {}
                    }
                }
                progress(last, self.source.total);
                window_start = last + 1;
            }
        };
        let Some(first) = next_page(&mut unavailable)? else {
            return Ok(if stop.stopped() {
                Outcome::Cancelled
            } else {
                Outcome::NoText
            });
        };
        let mut pending = Some(first);
        destination.write(store, &|| snapshot::check(stop), |file| {
            let pages = std::iter::from_fn(|| match pending.take() {
                Some(page) => Some(Ok(page)),
                None => next_page(&mut unavailable).transpose(),
            });
            docx::write(BufWriter::new(file), pages, self.fallback_rtl, &|| {
                stop.stopped()
            })
        })?;
        Ok(Outcome::Saved { unavailable })
    }
}
