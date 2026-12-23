//! Portioned multi-page Copy for large PDF selections.
//!
//! Reads off-screen pages in bounded portions (`COPY_PORTION_PAGES`) through a
//! short-lived engine session, extracts plain text page by page, and appends
//! directly into one output `String` so a 2,000-page "Select All -> Copy"
//! never holds all pages' inventories or text twice in memory.
use super::{Inventory, text_query};
use crate::{application::grant::Grant, engine::Reply, session::Session};
use serde::Deserialize;
use serde_json::Value;
use std::{cell::Cell, path::Path, time::Duration};

/// Maximum number of pages requested per portion during multi-page Copy.
pub(crate) const COPY_PORTION_PAGES: usize = 64;
/// Upper bound on clipboard text size (256 MiB) so extreme copies fail cleanly
/// with a user-visible notice instead of exhausting memory.
pub(crate) const MAX_COPY_BYTES: usize = 256 << 20;
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);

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
        .filter(|c| matches!(c, '-' | '\u{ad}'));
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
                .strip_suffix(['-', '\u{ad}'])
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
            " "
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

fn open_copy_session(path: &Path, revision: &str) -> Result<Session, String> {
    let mut session =
        Session::open(path.to_path_buf(), revision.to_owned()).map_err(|e| e.to_string())?;
    loop {
        match session.next(OPEN_TIMEOUT) {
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
            None => {
                let _ = session.close();
                return Err("Timed out opening document for Copy".to_owned());
            }
        }
    }
}

enum PageReadError {
    Changed(String),
    Page(String),
    Transport(String),
}

fn read_one_page_text(
    session: &mut Session,
    generation: u64,
    page: usize,
    start_offset: usize,
    end_offset: Option<usize>,
) -> Result<String, PageReadError> {
    session
        .read_viewer_data(generation, text_query(page as u32))
        .map_err(|e| PageReadError::Transport(e.to_string()))?;
    let data = loop {
        match session.next(PAGE_TIMEOUT) {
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
    let Some(data) = data else {
        return Err(PageReadError::Page(format!(
            "Page {page} text is unavailable"
        )));
    };
    if start_offset == 0 && end_offset.is_none() {
        extract_plain_text(data).map_err(PageReadError::Page)
    } else {
        let inv = Inventory::from_data(data).map_err(PageReadError::Page)?;
        let start = start_offset.min(inv.end_offset());
        let end = end_offset.map_or(inv.end_offset(), |o| o.min(inv.end_offset()));
        inv.select(start, end)
            .map(|sel| sel.text.to_owned())
            .map_err(PageReadError::Page)
    }
}

/// Streams a PDF selection in bounded portions through one persistent engine
/// session, reopening if a page breaks the stream.
pub(crate) fn copy_pdf_file(
    grant: Grant,
    revision: String,
    request: &CopyRequest,
    collapse: bool,
) -> Result<CopyOutcome, String> {
    grant.recheck().map_err(|error| error.message)?;
    let mut session = Some(open_copy_session(&grant.path, &revision)?);
    let mut generation = 1u64;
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
            let req_gen = generation;
            generation = generation.saturating_add(1);
            let Some(active) = session.as_mut() else {
                emit(page, Err("Copy session closed".to_owned()));
                continue;
            };
            match read_one_page_text(active, req_gen, page, start_offset, end_offset) {
                Ok(text) => emit(page, Ok(text)),
                Err(PageReadError::Changed(error)) => return Err(error),
                Err(PageReadError::Page(error)) => emit(page, Err(error)),
                Err(PageReadError::Transport(error)) => {
                    grant.recheck().map_err(|error| error.message)?;
                    if let Ok(reopened) = open_copy_session(&grant.path, &revision)
                        && let Some(old) = session.replace(reopened)
                    {
                        let _ = old.close();
                    }
                    emit(page, Err(error));
                }
            }
        }
        Ok(())
    });
    if let Some(active) = session.take() {
        let _ = active.close();
    }
    grant.recheck().map_err(|error| error.message)?;
    outcome
}

#[cfg(all(test, unix))]
#[path = "copy_process_tests.rs"]
mod process_tests;
