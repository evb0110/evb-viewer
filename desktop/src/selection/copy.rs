//! Portioned multi-page Copy for large selections.
//!
//! Reads off-screen pages in bounded portions (`COPY_PORTION_PAGES`) through a
//! short-lived engine session, extracts plain text page by page, and appends
//! directly into one output `String` so a 2,000-page "Select All -> Copy"
//! never holds all pages' inventories or text twice in memory.
use super::{Inventory, djvu_text_query, text_query};
use crate::{
    application::grant::Grant,
    djvu,
    engine::{ComponentGrant, Error, Reply},
    ocr::layout,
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
    pub first_text: Option<String>,
    /// Pre-sliced text for `last_page` when already resident and `last_page != first_page`.
    pub last_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyOutcome {
    pub text: String,
    pub copied_pages: usize,
    pub failed_pages: usize,
    pub truncated: bool,
}

impl CopyOutcome {
    pub(crate) fn total_pages(&self) -> usize {
        self.copied_pages + self.failed_pages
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
pub(crate) fn extract_plain_text(data: Value) -> Result<String, String> {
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
    Ok(out)
}

/// Normalizes line breaks inside paragraphs while preserving blank-line breaks.
pub(crate) fn collapse_paragraphs(text: &str) -> String {
    let mut output = String::new();
    append_page_text(&mut output, text, true, usize::MAX, &mut false);
    output
}

/// What a page writes where it breaks a word at a line's end: LaTeX fonts often
/// U+2010, text recognition `¬`.
const LINE_HYPHENS: [char; 4] = ['-', '\u{ad}', '\u{2010}', '\u{ac}'];

// An empty page contributes no separator. Each other page starts on a new
// line. A blank line between nonempty lines starts a new paragraph.
fn append_page_text(
    output: &mut String,
    raw: &str,
    collapse: bool,
    max_bytes: usize,
    paragraph_break: &mut bool,
) -> bool {
    if raw.is_empty() {
        return true;
    }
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
        .filter(|c| LINE_HYPHENS.contains(c));
    let restore_at = output.len() - last_hyphen.map_or(0, char::len_utf8);
    let mut blank = *paragraph_break;
    for line in text.split('\n') {
        let piece = line.trim();
        if piece.is_empty() {
            blank = true;
            continue;
        }
        let joined = if !blank && piece.chars().next().is_some_and(char::is_lowercase) {
            output
                .strip_suffix(LINE_HYPHENS)
                .filter(|prefix| prefix.chars().next_back().is_some_and(char::is_alphabetic))
                .map(str::len)
        } else {
            None
        };
        let sep = if output.is_empty() || joined.is_some() {
            ""
        } else if blank {
            "\n\n"
        } else {
            layout::line_joint(output.chars().next_back(), piece.chars().next())
        };
        let end = joined.unwrap_or(output.len());
        if end.saturating_add(sep.len()).saturating_add(piece.len()) > max_bytes {
            output.truncate(restore_at);
            if let Some(c) = last_hyphen {
                output.push(c);
            }
            return false;
        }
        output.truncate(end);
        output.push_str(sep);
        output.push_str(piece);
        blank = false;
    }
    *paragraph_break = blank;
    true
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
        &mut dyn FnMut(usize, Result<String, String>),
    ) -> Result<(), String>,
{
    let mut output = String::new();
    let mut paragraph_break = false;
    let mut copied_pages = 0usize;
    let mut failed_pages = 0usize;
    let mut truncated = false;

    if request.first_page == 0 || request.first_page > request.last_page {
        return Ok(CopyOutcome {
            text: output,
            copied_pages,
            failed_pages,
            truncated,
        });
    }

    let mut page = request.first_page;
    while page <= request.last_page && !truncated {
        let end = request
            .last_page
            .min(page.saturating_add(COPY_PORTION_PAGES - 1));
        let mut to_read = Vec::with_capacity(end - page + 1);
        for p in page..=end {
            let preloaded = if p == request.first_page {
                request.first_text.as_deref()
            } else if p == request.last_page {
                request.last_text.as_deref()
            } else {
                None
            };
            if preloaded.is_none() {
                to_read.push(p);
            }
        }

        // Handle any leading preloaded first_page before reading the rest of the portion.
        if page == request.first_page
            && let Some(first) = request.first_text.as_deref()
        {
            if append_page_text(
                &mut output,
                first,
                collapse_paragraphs,
                max_bytes,
                &mut paragraph_break,
            ) {
                copied_pages += 1;
            } else {
                truncated = true;
            }
        }

        if !truncated && let Some(&last_read) = to_read.last() {
            let full = Cell::new(output.len() == max_bytes);
            let mut pending = to_read.into_iter().take_while(|_| !full.get());
            read_portion(&mut pending, &mut |p, result| match result {
                Ok(text) => {
                    if append_page_text(
                        &mut output,
                        &text,
                        collapse_paragraphs,
                        max_bytes,
                        &mut paragraph_break,
                    ) {
                        copied_pages += 1;
                        full.set(output.len() == max_bytes && p != last_read);
                    } else {
                        full.set(true);
                    }
                }
                Err(_) => failed_pages += 1,
            })?;
            truncated = full.get();
        }

        // Handle a trailing preloaded last_page after reading preceding pages in the portion.
        if !truncated
            && request.last_page != request.first_page
            && end == request.last_page
            && let Some(last) = request.last_text.as_deref()
        {
            if append_page_text(
                &mut output,
                last,
                collapse_paragraphs,
                max_bytes,
                &mut paragraph_break,
            ) {
                copied_pages += 1;
            } else {
                truncated = true;
            }
        }

        page = end.saturating_add(1);
    }

    Ok(CopyOutcome {
        text: output,
        copied_pages,
        failed_pages,
        truncated,
    })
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
) -> Result<String, String> {
    if start_offset == 0 && end_offset.is_none() && data["op"] != "page-text" {
        return extract_plain_text(data);
    }
    let inv = Inventory::from_data(data)?;
    let start = start_offset.min(inv.end_offset());
    let end = end_offset.map_or(inv.end_offset(), |o| o.min(inv.end_offset()));
    inv.select(start, end).map(|sel| sel.text.to_owned())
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
                data.and_then(|data| page_text(data, start_offset, end_offset)),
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
mod process_tests;

#[cfg(test)]
mod line_hyphen_tests {
    use super::*;

    #[test]
    fn a_word_broken_with_any_hyphen_is_joined() {
        for hyphen in LINE_HYPHENS {
            let text = format!("infor{hyphen}\nmation");
            assert_eq!(collapse_paragraphs(&text), "information", "{hyphen:?}");
        }
        // A sign that does not follow a letter stays, and so does a compound's second half.
        assert_eq!(collapse_paragraphs("p \u{ac}\nq"), "p \u{ac} q");
        assert_eq!(
            collapse_paragraphs("Karl\u{2010}\nMarx"),
            "Karl\u{2010} Marx"
        );
    }

    #[test]
    fn a_page_that_does_not_fit_gives_the_hyphen_back() {
        let mut output = "infor\u{2010}".to_owned();
        let room = output.len();
        assert!(!append_page_text(
            &mut output,
            "mation is long",
            true,
            room,
            &mut false
        ));
        assert_eq!(output, "infor\u{2010}");
    }
}
