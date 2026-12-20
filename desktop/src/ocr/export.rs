//! Export DOCX (A05), after Electron's `exportTextAsDocx` and `docxExportStream.ts`: every page's
//! text from the bytes the views show, the text review's draft for a page that has one, written as it
//! is read into a private file beside the destination. Only a complete file is published, by an atomic
//! rename; a stop or a failure removes the private file and leaves the destination as it was.
use super::{
    catalog::{self, Read},
    docx::{self, DocxPage},
    review::{self, Draft, Page},
};
use crate::store::{drill, fsio, replace};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufWriter},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Pages read per engine run, as `DOCUMENT_TEXT_CATALOG_PAGE_WINDOW` windows the catalog.
const WINDOW: u32 = 64;

pub struct Request {
    /// The bytes the views show: the working revision, or the file as opened.
    pub input: PathBuf,
    pub pages: u32,
    pub destination: PathBuf,
    /// The review's drafts by page digest; a page whose draft changed anything exports as reviewed.
    pub reviewed: HashMap<String, Draft>,
    /// A right-to-left OCR language was chosen: a paragraph without a strong letter reads that way.
    pub fallback_rtl: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Written; these pages had no readable text (at most six named, as Electron's notice does).
    Saved {
        unavailable: Vec<u32>,
    },
    /// No page has text: nothing was written.
    NoText,
    Cancelled,
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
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

/// Runs the export; `progress` hears pages read of all. Call it off the interface thread.
pub fn run(request: &Request, cancel: &Cancel, progress: &dyn Fn(u32, u32)) -> io::Result<Outcome> {
    let mut unavailable = Vec::new();
    let mut window_start = 1;
    let mut queued: std::collections::VecDeque<DocxPage> = Default::default();
    // The first page with text decides whether there is a document to write at all.
    let mut next_page = |unavailable: &mut Vec<u32>| -> io::Result<Option<DocxPage>> {
        loop {
            if let Some(page) = queued.pop_front() {
                return Ok(Some(page));
            }
            if window_start > request.pages || cancel.cancelled() {
                return Ok(None);
            }
            let last = (window_start + WINDOW - 1).min(request.pages);
            let numbers: Vec<u32> = (window_start..=last).collect();
            let read = catalog::read_pages(&request.input, &numbers)
                .map_err(|error| io::Error::other(format!("{}: {}", error.code, error.message)))?;
            for (number, page) in read {
                drill::delay_at("docx-page");
                match page {
                    Read::Page(page) => {
                        let docx = to_docx(&page, &request.reviewed);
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
            progress(last, request.pages);
            window_start = last + 1;
        }
    };
    let Some(first) = next_page(&mut unavailable)? else {
        return Ok(if cancel.cancelled() {
            Outcome::Cancelled
        } else {
            Outcome::NoText
        });
    };
    let temp = replace::sibling_temp(&request.destination);
    let written = (|| {
        let file = File::create_new(&temp)?;
        let mut pending = Some(first);
        let pages = std::iter::from_fn(|| match pending.take() {
            Some(page) => Some(Ok(page)),
            None => next_page(&mut unavailable).transpose(),
        });
        let mut out = BufWriter::new(&file);
        docx::write(&mut out, pages, request.fallback_rtl, &|| {
            cancel.cancelled()
        })?;
        drop(out);
        file.sync_all()?;
        if cancel.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        publish(&temp, &request.destination)
    })();
    match written {
        Ok(()) => Ok(Outcome::Saved { unavailable }),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            if error.kind() == io::ErrorKind::Interrupted {
                Ok(Outcome::Cancelled)
            } else {
                Err(error)
            }
        }
    }
}

/// Puts the finished file in place in one step; a file already there was chosen to be replaced.
pub(crate) fn publish(temp: &Path, destination: &Path) -> io::Result<()> {
    if destination.exists() {
        replace::atomic_replace(temp, destination, None, &mut || Ok(()))
    } else {
        fsio::retry_windows(|| fs::rename(temp, destination))?;
        fsio::sync_parent(destination);
        Ok(())
    }
}
