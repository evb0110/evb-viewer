//! One page of the document's text, as the review and DOCX read it (Electron `readDocumentTextWindow`
//! with `streamPdfPageTexts`' `catalog` purpose). A pure EVB OCR page is its layer's decoded lines and
//! their layout. Any other page is the text the search indexes. D28: Electron's catalog projection of
//! born-digital pages (multi-column bands, tagged-table vetoes) is not ported; those pages read in
//! M16's `visible-search` projection, as Next's search shows them, and carry no layout to correct.
use super::{layout, review::Page};
use crate::{
    engine::{self, Error, Scratch},
    search::{self, text::PageText},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Visibility {
    evb_ocr_layer: bool,
    painted_text: bool,
    hidden_text: bool,
    uncertain: Option<String>,
    unsupported: Option<String>,
    evb_ocr_lines: Option<Vec<layout::Line>>,
}

/// The page's catalog digest: `digest([String(pageNumber), text])`.
fn digest(number: u32, text: &str) -> String {
    let mut hash = Sha256::new();
    for part in [number.to_string().as_str(), text] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    crate::store::witness::hex(&hash.finalize())
}

/// What a page holds for the review: its text, or why it has none.
pub enum Read {
    Page(Page),
    /// The page has no text.
    Empty,
    /// The reader declined the page.
    Unavailable,
}

/// Reads page `number` of `path`. Runs the engine: call it off the interface thread.
pub fn read_page(path: &Path, number: u32) -> Result<Read, Error> {
    let scratch = Scratch::create()?;
    let inspected = engine::run(
        &[path],
        &scratch,
        json!({"kind": "pdf-operation", "options": {"operation": "ocrTextVisibility",
            "afterPage": 0, "pages": [number], "payload": "with-evb-ocr-text"}}),
    )?;
    let pages: Vec<Visibility> = serde_json::from_value(inspected.report["data"]["pages"].clone())
        .map_err(|error| Error::new("protocol", error))?;
    if let Some(page) = pages.into_iter().next()
        && page.evb_ocr_layer
        && !page.painted_text
        && !page.hidden_text
        && page.uncertain.is_none()
        && page.unsupported.is_none()
        && let Some(lines) = page.evb_ocr_lines
    {
        let text = search::text::ocr_lines_text(lines.iter().map(|line| line.text.as_str()));
        if text.trim().is_empty() {
            return Ok(Read::Empty);
        }
        return Ok(Read::Page(Page {
            number,
            digest: digest(number, &text),
            layout: Some(layout::read(&lines)),
            text,
        }));
    }
    let result = engine::run(
        &[path],
        &scratch,
        json!({"kind": "search", "options": {"op": "text", "purpose": "visible-search", "pages": [number]}}),
    )?;
    let output = result
        .output
        .ok_or_else(|| Error::new("protocol", "the text job wrote no pages"))?;
    for line in BufReader::new(File::open(output)?).split(b'\n') {
        let (page, text) = search::pdf_line(&line?)?;
        if page != number {
            continue;
        }
        return Ok(match text {
            PageText::Text { text, .. } if !text.trim().is_empty() => Read::Page(Page {
                number,
                digest: digest(number, &text),
                layout: None,
                text,
            }),
            PageText::Text { .. } => Read::Empty,
            PageText::Unavailable | PageText::OverBudget => Read::Unavailable,
        });
    }
    Ok(Read::Empty)
}
