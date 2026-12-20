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
    Ok(read_pages(path, &[number])?
        .into_iter()
        .next()
        .map_or(Read::Empty, |(_, read)| read))
}

/// Reads `numbers` of `path` with two engine runs: the OCR layers of all, then the text of the rest.
/// Pages past the document's end are left out.
pub fn read_pages(path: &Path, numbers: &[u32]) -> Result<Vec<(u32, Read)>, Error> {
    let scratch = Scratch::create()?;
    let inspected = engine::run(
        &[path],
        &scratch,
        json!({"kind": "pdf-operation", "options": {"operation": "ocrTextVisibility",
            "afterPage": 0, "pages": numbers, "payload": "with-evb-ocr-text"}}),
    )?;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Numbered {
        page_number: u32,
        #[serde(flatten)]
        visibility: Visibility,
    }
    let pages: Vec<Numbered> = serde_json::from_value(inspected.report["data"]["pages"].clone())
        .map_err(|error| Error::new("protocol", error))?;
    let mut read: std::collections::BTreeMap<u32, Read> = std::collections::BTreeMap::new();
    for Numbered {
        page_number: number,
        visibility: page,
    } in pages
    {
        if page.evb_ocr_layer
            && !page.painted_text
            && !page.hidden_text
            && page.uncertain.is_none()
            && page.unsupported.is_none()
            && let Some(lines) = page.evb_ocr_lines
        {
            let text = search::text::ocr_lines_text(lines.iter().map(|line| line.text.as_str()));
            read.insert(
                number,
                if text.trim().is_empty() {
                    Read::Empty
                } else {
                    Read::Page(Page {
                        number,
                        digest: digest(number, &text),
                        layout: Some(layout::read(&lines)),
                        text,
                    })
                },
            );
        }
    }
    let rest: Vec<u32> = numbers
        .iter()
        .copied()
        .filter(|n| !read.contains_key(n))
        .collect();
    if !rest.is_empty() {
        let result = engine::run(
            &[path],
            &scratch,
            json!({"kind": "search", "options": {"op": "text", "purpose": "visible-search", "pages": rest}}),
        )?;
        let output = result
            .output
            .ok_or_else(|| Error::new("protocol", "the text job wrote no pages"))?;
        for line in BufReader::new(File::open(output)?).split(b'\n') {
            let (number, text) = search::pdf_line(&line?)?;
            read.insert(
                number,
                match text {
                    PageText::Text { text, .. } if !text.trim().is_empty() => Read::Page(Page {
                        number,
                        digest: digest(number, &text),
                        layout: None,
                        text,
                    }),
                    PageText::Text { .. } => Read::Empty,
                    PageText::Unavailable | PageText::OverBudget => Read::Unavailable,
                },
            );
        }
    }
    Ok(read.into_iter().collect())
}
