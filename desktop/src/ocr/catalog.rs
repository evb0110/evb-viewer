//! One page of the document's text, as the review and DOCX read it (Electron `readDocumentTextWindow`
//! with `streamPdfPageTexts`' `catalog` purpose). A pure EVB OCR page is its layer's decoded lines and
//! their layout. Other pages use the catalog's printable annotations and logical text replacements.
//! Multi-column bands and tagged-table ordering are still read in the desktop's flat item order.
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

/// Content digest for a review page: hashes page text plus OCR line geometry when present.
/// Page ownership across structural edits is tracked separately by `Drafts` via `PageMap`.
fn digest(text: &str, lines: Option<&[layout::Line]>) -> String {
    let mut hash = Sha256::new();
    hash.update(text.as_bytes());
    hash.update([0]);
    if let Some(lines) = lines {
        hash.update([1]);
        for line in lines {
            hash.update(line.block.to_le_bytes());
            hash.update(line.left.to_bits().to_le_bytes());
            hash.update(line.right.to_bits().to_le_bytes());
            hash.update(line.baseline.to_bits().to_le_bytes());
            hash.update(line.size.to_bits().to_le_bytes());
        }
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

/// Builds a review `Page` from a pure EVB OCR layer's decoded lines.
#[cfg(test)]
pub(crate) fn from_evb_ocr_lines(number: u32, lines: &[layout::Line]) -> Read {
    from_evb_ocr_lines_with_evidence(number, lines, &[])
}

pub(crate) fn from_evb_ocr_lines_with_evidence(
    number: u32,
    lines: &[layout::Line],
    extra_evidence: &[&str],
) -> Read {
    let text = search::text::joined(&search::text::ocr_lines_text(
        lines.iter().map(|line| line.text.as_str()),
    ));
    if text.trim().is_empty() {
        Read::Empty
    } else {
        let (layout, word_map) = layout::read_mapped_with_evidence(lines, extra_evidence);
        Read::Page(Page {
            number,
            incomplete: false,
            digest: digest(&text, Some(lines)),
            layout: Some(layout),
            word_map: Some(word_map),
            text,
        })
    }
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
    let mut ocr_pages: Vec<(u32, Vec<layout::Line>)> = Vec::new();
    let mut ocr_numbers: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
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
            ocr_numbers.insert(number);
            ocr_pages.push((number, lines));
        }
    }
    let rest: Vec<u32> = numbers
        .iter()
        .copied()
        .filter(|n| !ocr_numbers.contains(n))
        .collect();
    let fetched = if !rest.is_empty() {
        collect_text_pages(&rest, |chunk_pages| {
            let result = engine::run(
                &[path],
                &scratch,
                json!({"kind": "search", "options": {"op": "text", "purpose": "catalog", "pages": chunk_pages}}),
            )?;
            let page_count = result.report["value"]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok());
            let output = result
                .output
                .ok_or_else(|| Error::new("protocol", "the text job wrote no pages"))?;
            let mut parsed = Vec::with_capacity(chunk_pages.len());
            for line in BufReader::new(File::open(&output)?).split(b'\n') {
                parsed.push(search::pdf_line(&line?)?);
            }
            let _ = std::fs::remove_file(&output);
            Ok((parsed, page_count))
        })?
    } else {
        std::collections::BTreeMap::new()
    };
    let mut evidence: Vec<&str> = Vec::new();
    for (_, lines) in &ocr_pages {
        for line in lines {
            if !line.text.is_empty() {
                evidence.push(line.text.as_str());
            }
        }
    }
    for page_text in fetched.values() {
        if let PageText::Text { text, .. } = page_text
            && !text.is_empty()
        {
            evidence.push(text.as_str());
        }
    }
    let mut read: std::collections::BTreeMap<u32, Read> = std::collections::BTreeMap::new();
    for (number, lines) in &ocr_pages {
        read.insert(
            *number,
            from_evb_ocr_lines_with_evidence(*number, lines, &evidence),
        );
    }
    for (number, text) in &fetched {
        read.insert(
            *number,
            match text {
                PageText::Text { text, incomplete } if !text.trim().is_empty() => {
                    let text = crate::selection::hyphen::resolve_broken_lines(text, &evidence);
                    Read::Page(Page {
                        number: *number,
                        incomplete: *incomplete,
                        digest: digest(&text, None),
                        layout: None,
                        word_map: None,
                        text,
                    })
                }
                PageText::Text { .. } => Read::Empty,
                PageText::Unavailable | PageText::OverBudget => Read::Unavailable,
            },
        );
    }
    Ok(read.into_iter().collect())
}

/// Loops `fetch` until every requested in-range page has been returned, failing loudly if
/// the engine stops making progress with requested pages still missing.
fn collect_text_pages<F>(
    wanted: &[u32],
    mut fetch: F,
) -> Result<std::collections::BTreeMap<u32, PageText>, Error>
where
    F: FnMut(&[u32]) -> Result<(Vec<(u32, PageText)>, Option<u32>), Error>,
{
    let mut unique_wanted: Vec<u32> = wanted.to_vec();
    unique_wanted.sort_unstable();
    unique_wanted.dedup();
    let mut remaining = unique_wanted.clone();
    let mut collected = std::collections::BTreeMap::new();
    let mut reported_page_count: Option<u32> = None;

    while !remaining.is_empty() {
        let (chunk, page_count) = fetch(&remaining)?;
        if let Some(count) = page_count {
            if let Some(prev) = reported_page_count
                && count != prev
            {
                return Err(Error::new(
                    "protocol",
                    format!("the text job page count changed from {prev} to {count}"),
                ));
            }
            reported_page_count = Some(count);
        }
        let before = collected.len();
        for (number, text) in chunk {
            if remaining.binary_search(&number).is_ok() {
                collected.insert(number, text);
            }
        }
        let limit = reported_page_count.unwrap_or(u32::MAX);
        remaining.retain(|page| *page <= limit && !collected.contains_key(page));
        if !remaining.is_empty() && collected.len() == before {
            let expected = unique_wanted.iter().filter(|&&page| page <= limit).count();
            return Err(Error::new(
                "protocol",
                format!(
                    "the text job wrote {} of {expected} requested pages",
                    collected.len()
                ),
            ));
        }
    }
    let limit = reported_page_count.unwrap_or(u32::MAX);
    let expected = unique_wanted.iter().filter(|&&page| page <= limit).count();
    if collected.len() != expected {
        return Err(Error::new(
            "protocol",
            format!(
                "the text job wrote {} of {expected} requested pages",
                collected.len()
            ),
        ));
    }
    Ok(collected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_text(label: &str) -> PageText {
        PageText::Text {
            text: label.to_owned(),
            incomplete: false,
        }
    }

    #[test]
    fn loops_until_every_requested_page_is_written() {
        let mut calls = Vec::new();
        let pages = collect_text_pages(&[1, 2, 3, 4, 5], |chunk| {
            calls.push(chunk.to_vec());
            let written = chunk
                .iter()
                .take(2)
                .map(|&page| (page, page_text(&format!("p{page}"))))
                .collect();
            Ok((written, Some(5)))
        })
        .unwrap();

        assert_eq!(calls, vec![vec![1, 2, 3, 4, 5], vec![3, 4, 5], vec![5]]);
        assert_eq!(pages.len(), 5);
        for page in 1..=5 {
            assert_eq!(pages[&page], page_text(&format!("p{page}")));
        }
    }

    #[test]
    fn fails_loudly_when_engine_drops_requested_pages() {
        let mut round = 0usize;
        let error = collect_text_pages(&[1, 2, 3, 4], |chunk| {
            round += 1;
            if round == 1 {
                Ok((
                    chunk
                        .iter()
                        .take(2)
                        .map(|&page| (page, page_text(&format!("p{page}"))))
                        .collect(),
                    Some(4),
                ))
            } else {
                Ok((Vec::new(), Some(4)))
            }
        })
        .unwrap_err();

        assert_eq!(error.code, "protocol");
        assert!(
            error.message.contains("2 of 4"),
            "expected missing page count in error, got: {}",
            error.message
        );
    }

    #[test]
    fn fails_loudly_when_engine_repeats_or_returns_unrequested_pages() {
        let mut round = 0usize;
        let error = collect_text_pages(&[1, 2, 3], |_chunk| {
            round += 1;
            if round == 1 {
                Ok((vec![(1, page_text("p1"))], Some(3)))
            } else {
                Ok((vec![(1, page_text("p1")), (99, page_text("p99"))], Some(3)))
            }
        })
        .unwrap_err();

        assert_eq!(error.code, "protocol");
        assert!(error.message.contains("1 of 3"), "{}", error.message);
    }

    #[test]
    fn omits_pages_past_document_end_without_failing() {
        let pages = collect_text_pages(&[1, 2, 3, 4], |chunk| {
            let written = chunk
                .iter()
                .copied()
                .filter(|&page| page <= 2)
                .map(|page| (page, page_text(&format!("p{page}"))))
                .collect();
            Ok((written, Some(2)))
        })
        .unwrap();

        assert_eq!(pages.len(), 2);
        assert!(pages.contains_key(&1));
        assert!(pages.contains_key(&2));
    }

    #[test]
    fn logical_replacement_keeps_word_and_line_boundaries() {
        let project = |x: i32, y: i32, dir: &str, suffix: &str, eol: bool| {
            let item = |s: &str, actual, x, y, font: &str, eol| {
                json!({
                    "str":s, "actualText":actual, "dir":dir,
                    "transform":[12,0,0,12,x,y], "width":40,"height":40,
                    "fontName":font,"hasEOL":eol
                })
            };
            let line = json!([{"pageNumber":1,"view":[0,0,200,200]},
                {"content":{"items":[item("wide", true, 20, 80, "a", eol),
                                      item(suffix, false, x, y, "b", false)]}},null]);
            match search::pdf_line(&serde_json::to_vec(&line).unwrap())
                .unwrap()
                .1
            {
                PageText::Text { text, .. } => text,
                _ => panic!("missing generated catalog text"),
            }
        };
        assert_eq!(project(60, 80, "ltr", "spread", false), "widespread");
        assert_eq!(project(66, 80, "ltr", "spread", false), "wide spread");
        assert_eq!(project(60, 80, "ltr", "next", true), "wide\nnext");
        assert_eq!(project(20, 40, "ttb", "spread", false), "widespread");
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn printable_stamp_and_actual_text_reach_review_and_docx() {
        use crate::ocr::docx::{self, DocxPage};
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr-catalog.pdf");
        let numbered = read_pages(&fixture, &[1, 2, 3, 4, 5, 6]).unwrap();
        let mut text = Vec::new();
        let mut export = Vec::new();
        for (number, read) in numbered {
            match read {
                Read::Page(page) => {
                    text.push(page.text.clone());
                    export.push(Ok(DocxPage {
                        text: page.text,
                        layout: page.layout,
                        number: Some(number),
                        ..Default::default()
                    }));
                }
                Read::Empty => text.push(String::new()),
                Read::Unavailable => panic!("unavailable page {number}"),
            }
        }
        assert_eq!(
            text,
            [
                "Seal approved",
                "",
                "Seal approved",
                "office",
                "office",
                "The office is open."
            ]
        );
        let mut bytes = Vec::new();
        docx::write(&mut bytes, export, false, &|| false).unwrap();
        let (_, xml) = docx::tests::unzip(&bytes)
            .into_iter()
            .find(|(name, _)| name == "word/document.xml")
            .unwrap();
        assert_eq!(xml.matches(">Seal approved<").count(), 2);
        assert_eq!(xml.matches(">office<").count(), 2);
        assert_eq!(xml.matches(">The office is open.<").count(), 1);
    }
}
