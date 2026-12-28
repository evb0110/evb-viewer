//! Portioned multi-page Copy for large selections.
//!
//! Reads off-screen pages in bounded portions (`COPY_PORTION_PAGES`) through a
//! short-lived engine session, extracts plain text page by page, and appends
//! directly into one output `String` so a 2,000-page "Select All -> Copy"
//! never holds all pages' inventories or text twice in memory.
use super::{Inventory, djvu_text_query, hyphen::Breaks, text_query};
use crate::{
    application::grant::Grant,
    djvu,
    engine::{ComponentGrant, Error, Reply},
    session::Session,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::Cell,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// Maximum number of pages requested per portion during multi-page Copy.
pub(crate) const COPY_PORTION_PAGES: usize = 64;
/// Upper bound on clipboard text size (256 MiB) so extreme copies fail cleanly
/// with a user-visible notice instead of exhausting memory.
pub(crate) const MAX_COPY_BYTES: usize = 256 << 20;
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a wait for the engine asks whether the reading was stopped.
const STOP_POLL: Duration = Duration::from_millis(50);
/// As for the search of a DjVu: a large file takes long to open.
const DJVU_OPEN_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyRequest {
    pub first_page: usize,
    pub first_offset: usize,
    pub last_page: usize,
    /// `None` selects through the end of `last_page`.
    pub last_offset: Option<usize>,
    /// Pre-sliced text for `first_page` when already resident in memory.
    pub first_text: Option<CopyPage>,
    /// Pre-sliced text for `last_page` when already resident and `last_page != first_page`.
    pub last_text: Option<CopyPage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyPage {
    pub text: String,
    pub incomplete: bool,
}

/// Count every affected page, keeping only the first five runs for the notice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProblemPages {
    pub count: usize,
    pub runs: Vec<(usize, usize)>,
}

impl ProblemPages {
    pub fn add(&mut self, page: usize) {
        self.count += 1;
        if let Some((_, end)) = self.runs.last_mut()
            && *end + 1 == page
        {
            *end = page;
        } else if self.runs.len() < 5 {
            self.runs.push((page, page));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CopyOutcome {
    pub text: String,
    pub text_pages: Option<(usize, usize)>,
    pub problems: ProblemPages,
    pub total_pages: usize,
    pub truncated: bool,
}

impl CopyOutcome {
    pub(super) fn record(&mut self, page: usize, text: &str, incomplete: bool) {
        self.total_pages += 1;
        if incomplete {
            self.problems.add(page);
        }
        if !text.trim().is_empty() {
            self.text_pages.get_or_insert((page, page)).1 = page;
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum PlainTextData {
    Text { content: Option<PlainContent> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlainContent {
    items: Vec<PlainEntry>,
    #[serde(flatten)]
    flags: super::TextFlags,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PlainEntry {
    Item {
        str: String,
        #[serde(rename = "hasEOL", default)]
        has_eol: bool,
    },
    Marker {
        #[serde(rename = "type")]
        _kind: String,
    },
}

/// Extracts logical plain text directly from a `readViewerData {"kind":"text"}`
/// reply without allocating geometry runs, grapheme stops, or search indices.
fn extract_plain_text(data: Value) -> Result<CopyPage, String> {
    let PlainTextData::Text { content } =
        serde_json::from_value(data).map_err(|error| error.to_string())?;
    let content = content.ok_or_else(|| "The engine declined text extraction".to_owned())?;
    let mut out = String::new();
    for entry in content.items {
        if let PlainEntry::Item { str, has_eol } = entry {
            out.push_str(&str);
            if has_eol {
                out.push('\n');
            }
        }
    }
    Ok(CopyPage {
        text: out,
        incomplete: content.flags.incomplete(),
    })
}

/// Normalizes line breaks inside paragraphs while preserving blank-line breaks.
pub(crate) fn collapse_paragraphs(text: &str) -> String {
    let mut copy = CopyText::default();
    copy.append(text, true, usize::MAX);
    copy.finish()
}

#[derive(Default)]
pub(super) struct CopyText {
    output: String,
    paragraph_break: bool,
    breaks: Breaks,
}

impl CopyText {
    pub(super) fn gap(&mut self) {
        self.paragraph_break = true;
    }

    pub(super) fn finish(mut self) -> String {
        self.breaks.finish(&mut self.output);
        self.output
    }

    pub(super) fn append(&mut self, raw: &str, collapse: bool, max_bytes: usize) -> bool {
        if raw.is_empty() {
            self.gap();
            return true;
        }
        let output = &mut self.output;
        if !collapse {
            let separator = if output.is_empty() { "" } else { "\n" };
            if output
                .len()
                .saturating_add(separator.len())
                .saturating_add(raw.len())
                > max_bytes
            {
                return false;
            }
            output.push_str(separator);
            output.push_str(raw);
            return true;
        }
        let normalized;
        let text = if raw.contains('\r') {
            normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
            normalized.as_str()
        } else {
            raw
        };
        // A page is either copied whole or reported as truncated. Only a
        // trailing hyphen can be removed from text accepted on a prior page.
        let last_hyphen = output
            .chars()
            .next_back()
            .filter(|c| matches!(c, '-' | '\u{ad}'));
        let restore_at = output.len() - last_hyphen.map_or(0, char::len_utf8);
        let mut blank = self.paragraph_break;
        for line in text.split('\n') {
            let piece = line.trim();
            if piece.is_empty() {
                blank = true;
                continue;
            }
            let sep = if output.is_empty() || (!blank && self.breaks.tight(output, piece)) {
                ""
            } else if blank {
                "\n\n"
            } else {
                " "
            };
            if output
                .len()
                .saturating_add(sep.len())
                .saturating_add(piece.len())
                > max_bytes
            {
                output.truncate(restore_at);
                if let Some(c) = last_hyphen {
                    output.push(c);
                }
                return false;
            }
            output.push_str(sep);
            output.push_str(piece);
            blank = false;
        }
        self.paragraph_break = blank;
        true
    }
}

/// Runs a multi-page copy in portions of at most `COPY_PORTION_PAGES` pages,
/// appending each page straight into one `String` without buffering all pages.
pub(crate) fn copy_in_portions<F>(
    request: &CopyRequest,
    collapse_paragraphs: bool,
    max_bytes: usize,
    mut read_portion: F,
) -> Result<CopyOutcome, String>
where
    F: FnMut(
        &mut dyn Iterator<Item = usize>,
        &mut dyn FnMut(usize, Result<CopyPage, String>),
    ) -> Result<(), String>,
{
    let mut outcome = CopyOutcome::default();
    let mut copy = CopyText::default();
    if request.first_page == 0 || request.first_page > request.last_page {
        return Ok(outcome);
    }

    let append = |copy: &mut CopyText, outcome: &mut CopyOutcome, number, page: &CopyPage| {
        if !copy.append(&page.text, collapse_paragraphs, max_bytes) {
            outcome.truncated = true;
            return;
        }
        outcome.record(number, &page.text, page.incomplete);
    };
    let mut first = request.first_page;
    let mut last = request.last_page;
    if let Some(page) = &request.first_text {
        append(&mut copy, &mut outcome, first, page);
        first += 1;
    }
    let tail = request
        .last_text
        .as_ref()
        .filter(|_| request.last_page != request.first_page);
    if tail.is_some() {
        last -= 1;
    }

    while first <= last && !outcome.truncated {
        let end = last.min(first.saturating_add(COPY_PORTION_PAGES - 1));
        let full = Cell::new(copy.output.len() == max_bytes);
        let mut pending = (first..=end).take_while(|_| !full.get());
        read_portion(&mut pending, &mut |number, result| {
            match result {
                Ok(page) => append(&mut copy, &mut outcome, number, &page),
                Err(_) => {
                    copy.gap();
                    outcome.record(number, "", true);
                }
            }
            full.set(outcome.truncated || (copy.output.len() == max_bytes && number != end));
        })?;
        outcome.truncated = full.get();
        first = end + 1;
    }
    if !outcome.truncated
        && let Some(page) = tail
    {
        append(&mut copy, &mut outcome, request.last_page, page);
    }
    outcome.text = copy.finish();
    Ok(outcome)
}

/// The next reply. `None`: it did not come within `timeout`, or the reading was stopped.
fn next_reply(
    session: &mut Session,
    timeout: Duration,
    stopped: &dyn Fn() -> bool,
) -> Option<Result<Reply, Error>> {
    let deadline = Instant::now() + timeout;
    while !stopped() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Some(reply) = session.next(left.min(STOP_POLL)) {
            return Some(reply);
        }
    }
    None
}

fn open_copy_session(
    path: &Path,
    revision: &str,
    stopped: &dyn Fn() -> bool,
) -> Result<Session, String> {
    let mut session =
        Session::open(path.to_path_buf(), revision.to_owned()).map_err(|e| e.to_string())?;
    loop {
        match next_reply(&mut session, OPEN_TIMEOUT, stopped) {
            Some(Ok(Reply::Opened)) => return Ok(session),
            Some(Ok(Reply::Failed {
                generation: None,
                error,
            }))
            | Some(Err(error)) => {
                let _ = session.close();
                return Err(error.to_string());
            }
            Some(Ok(_)) => continue,
            // Dropping the session ends an engine that does not answer.
            None => {
                return Err("Timed out opening document for Copy".to_owned());
            }
        }
    }
}

/// The open file whose pages Copy reads. It is only read as long as it is still that file.
pub(crate) struct TextSource {
    grant: Grant,
    revision: String,
    /// Set for a DjVu: the other files it is made of.
    components: Option<Arc<[(ComponentGrant, String)]>>,
}

impl TextSource {
    pub(crate) fn pdf(grant: Grant, revision: String) -> Self {
        Self {
            grant,
            revision,
            components: None,
        }
    }

    pub(crate) fn djvu(
        grant: Grant,
        revision: String,
        components: Arc<[(ComponentGrant, String)]>,
    ) -> Self {
        Self {
            grant,
            revision,
            components: Some(components),
        }
    }

    fn recheck(&self) -> Result<(), String> {
        match &self.components {
            None => self.grant.recheck().map_err(|error| error.message),
            Some(components) => {
                djvu::recheck(&self.grant, components).map_err(|error| error.message)
            }
        }
    }

    fn open(&self, stopped: &dyn Fn() -> bool) -> Result<Session, String> {
        match &self.components {
            None => open_copy_session(&self.grant.path, &self.revision, stopped),
            Some(components) => {
                djvu::reopen(&self.grant, &self.revision, components, DJVU_OPEN_TIMEOUT)
                    .map(|(session, _)| session)
                    .map_err(|error| error.message)
            }
        }
    }
}

enum PageReadError {
    Changed(String),
    Page(String),
    Transport(String),
}

fn read_page_data(
    session: &mut Session,
    generation: u64,
    page: usize,
    djvu: bool,
    stopped: &dyn Fn() -> bool,
) -> Result<Value, PageReadError> {
    if djvu {
        session.read_djvu(generation, djvu_text_query(page as u32))
    } else {
        session.read_viewer_data(generation, text_query(page as u32))
    }
    .map_err(|e| PageReadError::Transport(e.to_string()))?;
    let data = loop {
        match next_reply(session, PAGE_TIMEOUT, stopped) {
            Some(Ok(Reply::Data {
                generation: got,
                data,
                ..
            })) if got == generation => break data,
            Some(Ok(Reply::Failed {
                generation: Some(got),
                error,
            })) if got == generation => {
                return Err(if error.code == "stale-revision" {
                    PageReadError::Changed(error.to_string())
                } else {
                    PageReadError::Page(error.to_string())
                });
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => return Err(PageReadError::Transport(error.to_string())),
            None => {
                return Err(PageReadError::Transport(format!(
                    "Timed out reading page {page}"
                )));
            }
        }
    };
    data.ok_or_else(|| PageReadError::Page(format!("Page {page} text is unavailable")))
}

fn page_text(
    data: Value,
    start_offset: usize,
    end_offset: Option<usize>,
    multiple_pages: bool,
) -> Result<CopyPage, String> {
    if start_offset == 0 && end_offset.is_none() && data["op"] != "page-text" {
        return extract_plain_text(data);
    }
    let inv = Inventory::from_data(data)?;
    let start = start_offset.min(inv.end_offset());
    let end = end_offset.map_or(inv.end_offset(), |o| o.min(inv.end_offset()));
    let selected = inv.select(start, end)?.text;
    Ok(CopyPage {
        text: selected.to_owned(),
        incomplete: (start_offset == 0 || start < end)
            && inv.incomplete_for_copy(selected, multiple_pages),
    })
}

/// Why the text of pages could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// The file is no longer the one that was opened.
    Changed(String),
    /// The engine could not open the file.
    Engine(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed(message) | Self::Engine(message) => f.write_str(message),
        }
    }
}

/// One engine session that reads the text of pages off the screen, opened again after a page breaks
/// its stream.
struct PageReader<'a> {
    source: TextSource,
    session: Session,
    generation: u64,
    /// Asked while the engine works. Once true, the reader ends without waiting for the engine.
    stopped: &'a dyn Fn() -> bool,
}

impl<'a> PageReader<'a> {
    fn open(source: TextSource, stopped: &'a dyn Fn() -> bool) -> Result<Self, ReadError> {
        source.recheck().map_err(ReadError::Changed)?;
        let session = source
            .open(stopped)
            .map_err(|error| match source.recheck() {
                Ok(()) => ReadError::Engine(error),
                Err(changed) => ReadError::Changed(changed),
            })?;
        Ok(Self {
            source,
            session,
            generation: 0,
            stopped,
        })
    }

    /// The outer error ends the reading: the file is no longer the one that was opened. The inner
    /// error concerns this page alone.
    fn read(&mut self, page: usize) -> Result<Result<Value, String>, String> {
        self.generation += 1;
        let djvu = self.source.components.is_some();
        match read_page_data(&mut self.session, self.generation, page, djvu, self.stopped) {
            Ok(data) => Ok(Ok(data)),
            Err(PageReadError::Changed(error)) => Err(error),
            Err(PageReadError::Page(error)) => {
                if djvu {
                    // A page that cannot be read may be one of its files, replaced.
                    self.source.recheck()?;
                }
                Ok(Err(error))
            }
            Err(PageReadError::Transport(error)) if (self.stopped)() => Ok(Err(error)),
            Err(PageReadError::Transport(error)) => {
                self.source.recheck()?;
                if let Ok(reopened) = self.source.open(self.stopped) {
                    let _ = std::mem::replace(&mut self.session, reopened).close();
                }
                Ok(Err(error))
            }
        }
    }

    fn close(self) -> Result<(), String> {
        if (self.stopped)() {
            // The engine may be busy with a page nobody wants. Dropping the session ends it.
            drop(self.session);
        } else {
            let _ = self.session.close();
        }
        self.source.recheck()
    }
}

/// Streams a selection in bounded portions through one persistent engine
/// session, reopening if a page breaks the stream.
pub(crate) fn copy_file(
    source: TextSource,
    request: &CopyRequest,
    collapse: bool,
) -> Result<CopyOutcome, String> {
    let never = || false;
    let mut reader = PageReader::open(source, &never).map_err(|error| error.to_string())?;
    let outcome = copy_in_portions(request, collapse, MAX_COPY_BYTES, |chunk, emit| {
        for page in chunk {
            let start_offset = if page == request.first_page {
                request.first_offset
            } else {
                0
            };
            let end_offset = if page == request.last_page {
                request.last_offset
            } else {
                None
            };
            let data = reader.read(page)?;
            emit(
                page,
                data.and_then(|data| {
                    page_text(
                        data,
                        start_offset,
                        end_offset,
                        request.first_page != request.last_page,
                    )
                }),
            );
        }
        Ok(())
    });
    reader.close()?;
    outcome
}

/// Reads the text of a PDF's `pages` one after another and answers with what `take` made of each.
/// `stopped` ends the reading, also while the engine is at work.
///
/// The engine opens the file by its path, so only the check after the last page shows that the text
/// came from the file that was meant. Without it nothing is handed out.
pub(crate) fn read_pages<T>(
    grant: Grant,
    revision: String,
    pages: impl IntoIterator<Item = usize>,
    stopped: &dyn Fn() -> bool,
    mut take: impl FnMut(usize, Result<Inventory, String>) -> T,
) -> Result<Vec<T>, ReadError> {
    let mut reader = PageReader::open(TextSource::pdf(grant, revision), stopped)?;
    let mut taken = Vec::new();
    for page in pages {
        if stopped() {
            break;
        }
        let data = reader.read(page).map_err(ReadError::Changed)?;
        taken.push(take(page, data.and_then(Inventory::from_data)));
    }
    reader.close().map_err(ReadError::Changed)?;
    Ok(taken)
}

#[cfg(all(test, unix))]
#[path = "copy_process_tests.rs"]
pub(crate) mod process_tests;
