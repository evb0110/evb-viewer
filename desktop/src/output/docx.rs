//! A05. Read every catalog window from a single checked PDF. Apply the reviewed
//! text by page digest and stream Word XML into the guarded export destination.
use super::{
    OutputNotice, Source,
    publication::{Destination, Failure},
    snapshot,
};
use crate::{
    jobs::Stop,
    ocr::{
        catalog::{self, Read},
        docx::{self, DocxPage},
        review::{self, Drafts, Page},
    },
    shell::catalog::Strings,
    store::drill,
};
use std::{
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

const WINDOW: u32 = 64;

pub struct Request {
    pub source: Source,
    /// Optional 1-based physical pages to export in ascending order; `None` exports all pages (§7).
    pub pages: Option<Vec<u32>>,
    pub reviewed: Drafts,
    pub fallback_rtl: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Saved {
        unavailable: Vec<u32>,
        path: PathBuf,
    },
    NoText,
    Cancelled,
}

pub(super) fn supported(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("docx"))
}

pub(crate) fn to_docx(page: &Page, reviewed: &Drafts) -> DocxPage {
    match reviewed.applicable(page).filter(|draft| draft.changed()) {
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
    /// Approves `path` with the file that is there now. Call it when the chooser closes.
    pub fn choose(&self, path: &Path, strings: &Strings) -> Result<Destination, OutputNotice> {
        if !supported(path) {
            return Err(OutputNotice::plain(
                strings
                    .text("errors.browser.imageExtensionMismatch")
                    .replace("{extensions}", ".docx"),
            ));
        }
        if self.source.components.is_some() {
            return Err(OutputNotice::plain(
                strings.text("errors.ocr.exportDocx").to_owned(),
            ));
        }
        self.source
            .approve(path)
            .map_err(|error| OutputNotice::selection_failure(path, error, strings))
    }

    pub fn run(
        &self,
        destination: Destination,
        stop: &Stop,
        strings: &Strings,
        progress: &dyn Fn(u32, u32),
    ) -> Result<Outcome, OutputNotice> {
        let snapshot = match self.source.snapshot(stop) {
            Ok(snapshot) => snapshot,
            Err(_) if stop.stopped() => return Ok(Outcome::Cancelled),
            Err(error) if error.code == "revision" => {
                return Err(OutputNotice::diagnostic(
                    strings.text("errors.export.documentChanged").to_owned(),
                    error,
                )
                .with_receipt(strings.text("errors.save.documentChanged").to_owned()));
            }
            Err(error) => {
                let title = strings.text("errors.ocr.exportDocx");
                let receipt = format!("{title} · {}", error.message);
                return Err(OutputNotice::diagnostic(title.to_owned(), error).with_receipt(receipt));
            }
        };
        let input = &snapshot.inputs[0];
        let failed = |failure| match failure {
            Failure::Failed(error)
                if stop.stopped() && error.kind() == io::ErrorKind::Interrupted =>
            {
                Ok(Outcome::Cancelled)
            }
            failure => Err(failure.report(strings)),
        };
        let mut unreadable = 0usize;
        let target_pages: Vec<u32> = match &self.pages {
            Some(pages) => pages.clone(),
            None => (1..=self.source.total).collect(),
        };
        let total = target_pages.len() as u32;
        let mut unavailable = Vec::new();
        let mut offset: usize = 0;
        let mut queued: std::collections::VecDeque<DocxPage> = Default::default();
        // The first page with text decides whether there is a document to write at all.
        let mut next_page = |unavailable: &mut Vec<u32>| -> io::Result<Option<DocxPage>> {
            loop {
                if let Some(page) = queued.pop_front() {
                    return Ok(Some(page));
                }
                if offset >= target_pages.len() || stop.stopped() {
                    return Ok(None);
                }
                let end = (offset + WINDOW as usize).min(target_pages.len());
                let numbers = &target_pages[offset..end];
                let read =
                    catalog::read_pages(input, numbers, &|| stop.stopped()).map_err(|error| {
                        if error.code == "cancelled" {
                            io::ErrorKind::Interrupted.into()
                        } else {
                            io::Error::other(error.to_string())
                        }
                    })?;
                for (number, page) in requested_pages(numbers, read) {
                    snapshot::check(stop)?;
                    drill::delay_at("docx-page");
                    if matches!(&page, Read::Unavailable)
                        || matches!(&page, Read::Page(p) if p.incomplete)
                    {
                        unreadable += 1;
                        if unavailable.len() <= 5 {
                            unavailable.push(number);
                        }
                    }
                    if let Read::Page(page) = page {
                        let docx = to_docx(&page, &self.reviewed);
                        if !docx.text.trim().is_empty() {
                            queued.push_back(docx);
                        }
                    }
                }
                offset = end;
                progress(offset as u32, total);
            }
        };
        let mut pending = match next_page(&mut unavailable) {
            Ok(None) => {
                if stop.stopped() {
                    return Ok(Outcome::Cancelled);
                }
                if unreadable > 0 {
                    return Err(OutputNotice::plain(
                        strings.count("errors.copy.unreadable", unreadable),
                    ));
                }
                return Ok(Outcome::NoText);
            }
            Ok(Some(page)) => Some(page),
            Err(error) => return failed(error.into()),
        };
        match destination.write_document(
            self.source.store.root(),
            &|| snapshot::check(stop),
            |file| {
                let pages = std::iter::from_fn(|| match pending.take() {
                    Some(page) => Some(Ok(page)),
                    None => next_page(&mut unavailable).transpose(),
                });
                docx::write(BufWriter::new(file), pages, self.fallback_rtl, &|| {
                    stop.stopped()
                })?;
                Ok(!unavailable.is_empty())
            },
        ) {
            Ok((_, path)) => Ok(Outcome::Saved { unavailable, path }),
            Err(error) => failed(error),
        }
    }
}

fn requested_pages(
    numbers: &[u32],
    read: Vec<(u32, Read)>,
) -> impl Iterator<Item = (u32, Read)> + '_ {
    let mut replies: std::collections::BTreeMap<_, _> = read.into_iter().collect();
    numbers
        .iter()
        .map(move |&n| (n, replies.remove(&n).unwrap_or(Read::Unavailable)))
}

#[test]
fn a_short_catalog_marks_missing_requested_pages_unavailable() {
    let replies = vec![(1, Read::Empty), (3, Read::Empty)];
    let pages: Vec<_> = requested_pages(&[1, 2, 3, 5], replies).collect();
    assert!(matches!(
        &pages[..],
        [
            (1, Read::Empty),
            (2, Read::Unavailable),
            (3, Read::Empty),
            (5, Read::Unavailable)
        ]
    ));
}
