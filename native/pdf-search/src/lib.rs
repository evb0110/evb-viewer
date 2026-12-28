//! Unified document text search for EVB Viewer (desktop and browser WASM).
//!
//! `evb-pdf-search` builds and searches binary `EVBSIDX4` document text
//! indexes and raw page streams in memory. The index is a derived cache keyed
//! by document revision: a missing, malformed, older-format, or foreign-revision
//! index answers `{"stale":true}` so the caller rebuilds it from the document.

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
mod wasm;

#[cfg(feature = "job")]
pub mod job;

use evb_native_support::{NativeError, NativeErrorCode};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::OnceLock;
use unicode_normalization::char::{
    canonical_combining_class, decompose_canonical, is_combining_mark,
};
use unicode_normalization::{is_nfc_quick, is_nfd_quick, IsNormalized, UnicodeNormalization};

pub const MAGIC: &[u8; 8] = b"EVBSIDX4";
/// magic, page count, pages scanned, flags, revision length, record count, reserved.
pub const HEADER_SIZE: usize = 32;
/// page number and UTF-8 byte length.
pub const RECORD_SIZE: usize = 8;
const FLAG_TRUNCATED: u32 = 1;
const FLAG_INCOMPLETE_TEXT: u32 = 2;
const KNOWN_FLAGS: u32 = FLAG_TRUNCATED | FLAG_INCOMPLETE_TEXT;
pub const MAX_INDEX_BYTES: usize = 320 * 1024 * 1024;
/// Search reads stored page text in chunks of about this size; a larger page
/// is read whole.
pub const READ_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Ceilings on the text budget a caller may ask `index` to hold.
pub const MAX_PAGE_TEXT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_TOTAL_TEXT_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_DOCUMENT_REVISION_BYTES: usize = 8_192;
pub const MAX_QUERY_UTF16_UNITS: usize = 2_048;
pub const MAX_RESULT_LIMIT: usize = 500;
pub const MAX_MATCH_PAGE_LIMIT: usize = MAX_RESULT_LIMIT + 1;
pub const MAX_CONTEXT_CHARS: usize = 56;
const MISSING_TEXT_PAGE_SAMPLE: usize = 80;
/// Letters, numbers, marks, underscore and apostrophes join a word, as in
/// `packages/pdf-core/pdfSearchAlgorithms.ts`.
const WORD_CHARACTER_CLASS: &str = r"\p{L}\p{N}\p{M}_'’";

/// Binary page-record header: page_number (u32), flags (u32), text_byte_len (u32).
const PAGE_RECORD_HEADER_SIZE: usize = 12;
const PAGE_RECORD_FLAG_TEXT: u32 = 0;
const PAGE_RECORD_FLAG_OVER_BUDGET: u32 = 1;
const PAGE_RECORD_FLAG_INCOMPLETE_TEXT: u32 = 2;

pub const REQUEST_MAGIC: &[u8; 4] = b"EPSR";
pub const REQUEST_VERSION: u32 = 1;
const REQUEST_PREFIX_SIZE: usize = 12;

fn invalid_request(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message)
}

fn too_large(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::TooLarge, message)
}

#[derive(Debug, Clone, Copy)]
struct PageRecord {
    page_number: u32,
    offset: usize,
    byte_len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScanMetadata {
    page_count: u32,
    pages_scanned: u32,
    truncated: bool,
    incomplete_text: bool,
}

impl ScanMetadata {
    fn from_header_flags(page_count: u32, pages_scanned: u32, flags: u32) -> Option<Self> {
        (flags & !KNOWN_FLAGS == 0).then_some(Self {
            page_count,
            pages_scanned,
            truncated: flags & FLAG_TRUNCATED != 0,
            incomplete_text: flags & FLAG_INCOMPLETE_TEXT != 0,
        })
    }

    fn header_flags(self) -> u32 {
        let mut flags = 0;
        if self.truncated {
            flags |= FLAG_TRUNCATED;
        }
        if self.incomplete_text {
            flags |= FLAG_INCOMPLETE_TEXT;
        }
        flags
    }

    fn coverage(self, record_count: usize, written_pages: impl Iterator<Item = u32>) -> Coverage {
        let mut written = written_pages.peekable();
        let missing_text_page_sample = (1..=self.pages_scanned)
            .filter(|page_number| {
                while written
                    .next_if(|written_page| written_page < page_number)
                    .is_some()
                {}
                written.next_if_eq(page_number).is_none()
            })
            .take(MISSING_TEXT_PAGE_SAMPLE)
            .collect();
        Coverage {
            page_count: self.page_count,
            pages_scanned: self.pages_scanned,
            pages_written: u32::try_from(record_count).unwrap_or(u32::MAX),
            truncated: self.truncated,
            incomplete_text: self.incomplete_text,
            missing_text_page_sample,
        }
    }
}

#[derive(Debug)]
pub struct SearchIndex<R = Cursor<Vec<u8>>> {
    meta: ScanMetadata,
    records: Vec<PageRecord>,
    data: R,
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Clone, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub page_count: u32,
    pub pages_scanned: u32,
    pub pages_written: u32,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_text: bool,
    // The first scanned pages that carry no text, for OCR recommendations.
    pub missing_text_page_sample: Vec<u32>,
}

impl<R: Read + Seek> SearchIndex<R> {
    pub fn coverage(&self) -> Coverage {
        self.meta.coverage(
            self.records.len(),
            self.records.iter().map(|record| record.page_number),
        )
    }

    /// Visits the text of the given records, in increasing record order. Page
    /// text is stored back to back, so consecutive selected records that fit
    /// one bounded chunk are read with one seek and one read. Stopping a batch
    /// when a record index is skipped ensures a sparse page filter never reads
    /// unselected pages in between.
    fn visit_pages(
        &mut self,
        record_indices: &[usize],
        mut visit: impl FnMut(usize, u32, &str) -> Result<bool, NativeError>,
    ) -> Result<(), NativeError> {
        let io_error = |error: io::Error| NativeError::new(NativeErrorCode::Io, error.to_string());
        let mut buffer = Vec::new();
        let mut next = 0;
        while let Some(&first) = record_indices.get(next) {
            let start = self.records[first].offset;
            let mut previous = first;
            let span = record_indices[next..]
                .iter()
                .take_while(|&&index| {
                    let record = self.records[index];
                    let batched = index == first
                        || (index == previous + 1
                            && record.offset + record.byte_len - start <= READ_CHUNK_BYTES);
                    previous = index;
                    batched
                })
                .count();
            let last = self.records[record_indices[next + span - 1]];
            buffer.resize(last.offset + last.byte_len - start, 0);
            self.data
                .seek(SeekFrom::Start(start as u64))
                .map_err(io_error)?;
            self.data.read_exact(&mut buffer).map_err(io_error)?;
            for &index in &record_indices[next..next + span] {
                let record = self.records[index];
                let bytes = &buffer[record.offset - start..record.offset - start + record.byte_len];
                let text = std::str::from_utf8(bytes).map_err(|_| {
                    NativeError::new(
                        NativeErrorCode::CorruptXref,
                        "Search index text is not UTF-8",
                    )
                })?;
                if !visit(index, record.page_number, text)? {
                    return Ok(());
                }
            }
            next += span;
        }
        Ok(())
    }
}

impl<T: AsRef<[u8]>> SearchIndex<Cursor<T>> {
    /// Zero-copy visitor over in-memory indexes (`Cursor<&[u8]>` or
    /// `Cursor<Vec<u8>>`), avoiding the 4 MiB read buffer used for generic
    /// readers.
    fn visit_pages_borrowed(
        &self,
        record_indices: &[usize],
        mut visit: impl FnMut(usize, u32, &str) -> Result<bool, NativeError>,
    ) -> Result<(), NativeError> {
        let slice = self.data.get_ref().as_ref();
        for &index in record_indices {
            let record = self.records[index];
            let end = record.offset.checked_add(record.byte_len).ok_or_else(|| {
                NativeError::new(NativeErrorCode::Io, "Search index page range overflow")
            })?;
            let bytes = slice.get(record.offset..end).ok_or_else(|| {
                NativeError::new(NativeErrorCode::Io, "failed to fill whole buffer")
            })?;
            let text = std::str::from_utf8(bytes).map_err(|_| {
                NativeError::new(
                    NativeErrorCode::CorruptXref,
                    "Search index text is not UTF-8",
                )
            })?;
            if !visit(index, record.page_number, text)? {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// Reads only the header and table; page bytes stay in the reader.
pub fn parse_index<R: Read + Seek>(
    mut data: R,
    file_len: usize,
    expected_revision: &str,
) -> io::Result<Option<SearchIndex<R>>> {
    let mut header = [0; HEADER_SIZE];
    data.read_exact(&mut header)?;
    let [page_count, pages_scanned, flags, revision_len, record_count, reserved] =
        std::array::from_fn(|i| {
            u32::from_le_bytes(header[8 + i * 4..12 + i * 4].try_into().unwrap())
        });
    let (revision_len, record_count) = (revision_len as usize, record_count as usize);
    let Some(payload_len) = file_len
        .checked_sub(HEADER_SIZE)
        .and_then(|len| len.checked_sub(revision_len))
    else {
        return Ok(None);
    };
    let Some(meta) = ScanMetadata::from_header_flags(page_count, pages_scanned, flags) else {
        return Ok(None);
    };
    // Each distinct scanned page owns a table entry and at least one text byte.
    if &header[..8] != MAGIC
        || reserved != 0
        || pages_scanned > page_count
        || revision_len != expected_revision.len()
        || record_count > pages_scanned as usize
        || record_count > payload_len / (RECORD_SIZE + 1)
    {
        return Ok(None);
    }
    let mut revision = vec![0; revision_len];
    data.read_exact(&mut revision)?;
    if revision != expected_revision.as_bytes() {
        return Ok(None);
    }
    // `record_count` was bounded by the file's own length above.
    let mut table = vec![0; record_count * RECORD_SIZE];
    data.read_exact(&mut table)?;
    let mut records = Vec::with_capacity(record_count);
    let mut offset = HEADER_SIZE + revision_len + table.len();
    let mut previous_page = 0;
    for bytes in table.chunks_exact(RECORD_SIZE) {
        let page_number = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        let byte_len = u32::from_le_bytes(bytes[4..].try_into().unwrap()) as usize;
        if page_number <= previous_page
            || page_number > pages_scanned
            || byte_len == 0
            || byte_len > file_len - offset
        {
            return Ok(None);
        }
        records.push(PageRecord {
            page_number,
            offset,
            byte_len,
        });
        previous_page = page_number;
        offset += byte_len;
    }
    Ok((offset == file_len).then_some(SearchIndex {
        meta,
        records,
        data,
    }))
}

pub fn load_index_bytes<'a>(
    bytes: &'a [u8],
    expected_revision: &str,
) -> Result<Option<SearchIndex<Cursor<&'a [u8]>>>, NativeError> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(too_large(format!(
            "Search index exceeds the {MAX_INDEX_BYTES}-byte admission ceiling"
        )));
    }
    match parse_index(Cursor::new(bytes), bytes.len(), expected_revision) {
        Ok(index) => Ok(index),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(NativeError::new(
            NativeErrorCode::Io,
            format!("Search index could not be read: {error}"),
        )),
    }
}

/// The text one index holds, in UTF-8 bytes: the caller's budget, within the
/// ceilings above.
#[derive(Debug, Clone, Copy)]
pub struct TextBudget {
    pub page: usize,
    pub total: usize,
}

impl Default for TextBudget {
    fn default() -> Self {
        Self {
            page: MAX_PAGE_TEXT_BYTES,
            total: MAX_TOTAL_TEXT_BYTES,
        }
    }
}

impl TextBudget {
    pub fn validated(
        max_page_text_bytes: Option<usize>,
        max_total_text_bytes: Option<usize>,
    ) -> Result<Self, NativeError> {
        let ceiling = Self::default();
        let page = match max_page_text_bytes {
            None => ceiling.page,
            Some(value) if value == 0 || value > ceiling.page => {
                return Err(too_large(format!(
                    "maxPageTextBytes must be between 1 and {} bytes",
                    ceiling.page
                )));
            }
            Some(value) => value,
        };
        let total = match max_total_text_bytes {
            None => ceiling.total,
            Some(value) if value == 0 || value > ceiling.total => {
                return Err(too_large(format!(
                    "maxTotalTextBytes must be between 1 and {} bytes",
                    ceiling.total
                )));
            }
            Some(value) => value,
        };
        Ok(Self { page, total })
    }
}

struct ParsedBinaryPages<'a> {
    meta: ScanMetadata,
    pages: Vec<(u32, &'a str)>,
    total_text_bytes: usize,
}

impl ParsedBinaryPages<'_> {
    fn coverage(&self) -> Coverage {
        self.meta.coverage(
            self.pages.len(),
            self.pages.iter().map(|&(page_number, _)| page_number),
        )
    }
}

fn parse_binary_pages<'a>(
    payload: &'a [u8],
    page_count: Option<u32>,
    revision: &str,
    budget: TextBudget,
) -> Result<ParsedBinaryPages<'a>, NativeError> {
    if revision.is_empty() || revision.len() > MAX_DOCUMENT_REVISION_BYTES {
        return Err(invalid_request(
            "Search index document revision has an invalid length",
        ));
    }
    if page_count == Some(0) {
        return Err(invalid_request("Invalid pageCount: 0"));
    }
    let mut pages = Vec::new();
    let mut total_text_bytes = 0usize;
    let mut pages_seen = 0u32;
    let mut pages_scanned = 0u32;
    let mut truncated = false;
    let mut incomplete_text = false;
    let mut reported_over_budget = false;
    let mut offset = 0usize;

    while offset < payload.len() {
        let header_end = offset
            .checked_add(PAGE_RECORD_HEADER_SIZE)
            .filter(|&end| end <= payload.len())
            .ok_or_else(|| invalid_request("Invalid search index input page: truncated header"))?;
        let page_number = u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
        let flags = u32::from_le_bytes(payload[offset + 4..offset + 8].try_into().unwrap());
        let text_len =
            u32::from_le_bytes(payload[offset + 8..offset + 12].try_into().unwrap()) as usize;
        offset = header_end;

        let text_end = offset
            .checked_add(text_len)
            .filter(|&end| end <= payload.len())
            .ok_or_else(|| invalid_request("Invalid search index input page: truncated text"))?;
        let text_bytes = &payload[offset..text_end];
        offset = text_end;

        if reported_over_budget {
            return Err(invalid_request(format!(
                "Search index page {page_number} follows the page reported over the budget"
            )));
        }
        if page_number <= pages_seen || page_number > page_count.unwrap_or(u32::MAX) {
            return Err(invalid_request(format!(
                "Search index page {page_number} is out of order or outside the document"
            )));
        }
        pages_seen = page_number;

        let text = match flags {
            PAGE_RECORD_FLAG_OVER_BUDGET => {
                if text_len != 0 {
                    return Err(invalid_request(format!(
                        "Search index page {page_number} needs either text or overBudget"
                    )));
                }
                (truncated, reported_over_budget) = (true, true);
                continue;
            }
            PAGE_RECORD_FLAG_TEXT | PAGE_RECORD_FLAG_INCOMPLETE_TEXT => {
                std::str::from_utf8(text_bytes).map_err(|_| {
                    invalid_request(format!(
                        "Invalid search index input page {page_number}: text is not UTF-8"
                    ))
                })?
            }
            _ => {
                return Err(invalid_request(format!(
                    "Invalid search index input page {page_number}: unknown record flags {flags}"
                )));
            }
        };
        if truncated {
            continue;
        }
        if text_len > budget.page || total_text_bytes + text_len > budget.total {
            truncated = true;
            continue;
        }
        pages_scanned = page_number;
        incomplete_text |= flags == PAGE_RECORD_FLAG_INCOMPLETE_TEXT;
        if text_len > 0 {
            pages.push((page_number, text));
            total_text_bytes += text_len;
        }
    }

    Ok(ParsedBinaryPages {
        meta: ScanMetadata {
            page_count: page_count.unwrap_or(pages_seen),
            pages_scanned,
            truncated,
            incomplete_text,
        },
        pages,
        total_text_bytes,
    })
}

/// Reads binary page records `[page_number: u32 LE][flags: u32 LE][byte_len: u32 LE][utf8]`
/// and builds the index in memory. Pages must arrive in increasing order; a
/// page with no text is scanned but not stored. The first page over the budget,
/// received or reported, ends what is stored; a reported one is the producer's
/// last record, so anything after it is refused.
pub fn read_binary_pages(
    payload: &[u8],
    page_count: Option<u32>,
    revision: &str,
    budget: TextBudget,
) -> Result<SearchIndex, NativeError> {
    let parsed = parse_binary_pages(payload, page_count, revision, budget)?;
    let mut records = Vec::with_capacity(parsed.pages.len());
    let mut data = Vec::with_capacity(parsed.total_text_bytes);
    for (page_number, text) in parsed.pages {
        records.push(PageRecord {
            page_number,
            offset: data.len(),
            byte_len: text.len(),
        });
        data.extend_from_slice(text.as_bytes());
    }
    Ok(SearchIndex {
        meta: parsed.meta,
        records,
        data: Cursor::new(data),
    })
}

fn validate_serialized_index_layout(
    revision: &str,
    record_count: usize,
    total_text_bytes: usize,
) -> Result<(u32, u32, usize), NativeError> {
    let revision_len = u32::try_from(revision.len())
        .map_err(|_| invalid_request("Search index document revision exceeds u32 length"))?;
    let record_count_u32 = u32::try_from(record_count)
        .map_err(|_| too_large("Search index record count exceeds u32 limit"))?;
    let total_len = HEADER_SIZE
        .checked_add(revision.len())
        .and_then(|len| len.checked_add(record_count.checked_mul(RECORD_SIZE)?))
        .and_then(|len| len.checked_add(total_text_bytes))
        .ok_or_else(|| too_large("Search index size overflow"))?;
    if total_len > MAX_INDEX_BYTES {
        return Err(too_large(format!(
            "Search index exceeds the {MAX_INDEX_BYTES}-byte admission ceiling"
        )));
    }
    Ok((revision_len, record_count_u32, total_len))
}

fn write_index_header_and_records(
    output: &mut Vec<u8>,
    meta: ScanMetadata,
    revision: &str,
    revision_len: u32,
    record_count: u32,
    records: impl Iterator<Item = (u32, usize)>,
) -> Result<(), NativeError> {
    output.extend_from_slice(MAGIC);
    for value in [
        meta.page_count,
        meta.pages_scanned,
        meta.header_flags(),
        revision_len,
        record_count,
        0,
    ] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    output.extend_from_slice(revision.as_bytes());
    for (page_number, byte_len) in records {
        output.extend_from_slice(&page_number.to_le_bytes());
        let byte_len = u32::try_from(byte_len)
            .map_err(|_| too_large("Search index page exceeds u32 byte length"))?;
        output.extend_from_slice(&byte_len.to_le_bytes());
    }
    Ok(())
}

/// Serializes an in-memory `SearchIndex` into `EVBSIDX4` bytes.
pub fn serialize_index(index: &SearchIndex, revision: &str) -> Result<Vec<u8>, NativeError> {
    let text_bytes = index.data.get_ref();
    let (revision_len, record_count, total_len) =
        validate_serialized_index_layout(revision, index.records.len(), text_bytes.len())?;
    let mut output = Vec::with_capacity(total_len);
    write_index_header_and_records(
        &mut output,
        index.meta,
        revision,
        revision_len,
        record_count,
        index
            .records
            .iter()
            .map(|record| (record.page_number, record.byte_len)),
    )?;
    output.extend_from_slice(text_bytes);
    Ok(output)
}

pub struct SearchOptions {
    pub query: String,
    pub limit: usize,
    pub context_chars: usize,
    pub result_offset: Option<usize>,
    pub match_case: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    pub pages: Option<BTreeSet<u32>>,
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct SearchExcerpt {
    pub prefix: bool,
    pub suffix: bool,
    pub before: String,
    #[serde(rename = "match")]
    pub matched_text: String,
    pub after: String,
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub page_number: u32,
    pub page_match_index: usize,
    pub match_index: usize,
    pub start_offset: usize,
    pub end_offset: usize,
    pub excerpt: SearchExcerpt,
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub results: Vec<SearchMatch>,
    pub truncated: bool,
    pub page_count: u32,
    pub coverage: Coverage,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PageWindowMatch {
    pub page_match_index: usize,
    pub start_offset: usize,
    pub end_offset: usize,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MatchPageResponse {
    pub matches: Vec<PageWindowMatch>,
    pub truncated: bool,
    pub match_count: usize,
}

fn fold_search_ligature(character: char) -> Option<&'static str> {
    match character {
        '\u{fb00}' => Some("ff"),
        '\u{fb01}' => Some("fi"),
        '\u{fb02}' => Some("fl"),
        '\u{fb03}' => Some("ffi"),
        '\u{fb04}' => Some("ffl"),
        '\u{fb05}' | '\u{fb06}' => Some("st"),
        // Long s, as early printed books and their OCR spell it.
        '\u{17f}' => Some("s"),
        // A typographic apostrophe is the ASCII one. The left quote stays apart:
        // transliteration writes ayin with it and aleph with the apostrophe.
        '\u{2019}' => Some("'"),
        BROKEN_LINE => Some(""),
        _ => None,
    }
}

/// Stands in page text where a hyphen ended a line. "exam-/ple" is one word
/// without it and "COVID-/19" one with it, so a literal query finds the word
/// spelled either way. The text's own soft hyphens are left out of the index.
const BROKEN_LINE: char = '\u{ad}';

fn arabic_presentation(c: char) -> bool {
    matches!(c, '\u{fb50}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}')
}

fn push_search_character(output: &mut String, c: char) {
    if arabic_presentation(c) {
        unicode_normalization::char::decompose_compatible(c, |part| output.push(part));
    } else if let Some(replacement) = fold_search_ligature(c) {
        output.push_str(replacement);
    } else {
        output.push(c);
    }
}

/// Canonical composition plus the presentation ligatures PDF fonts emit and
/// long s; deliberately narrower than NFKC.
fn normalize_search_fragment(value: &str) -> String {
    let mut folded = String::with_capacity(value.len());
    for character in value.chars() {
        push_search_character(&mut folded, character);
    }
    folded.nfc().collect()
}

/// Scripts whose vowel points, cantillation, harakat or accents a search may
/// fold away, as a bit set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MarkScripts(u8);

impl MarkScripts {
    const NONE: Self = Self(0);
    const HEBREW: Self = Self(1);
    const ARABIC: Self = Self(2);
    const SYRIAC: Self = Self(4);
    const GREEK: Self = Self(8);
    const ALL: Self = Self(15);

    fn contains(self, script: Self) -> bool {
        self.0 & script.0 != 0
    }
}

/// A Greek letter; spacing accents such as `῍` are symbols, so their marks
/// never fold. The ranges are `\p{Script=Greek}` (a test checks every scalar
/// against the regex class); a regex match per mark cost more than the fold.
fn is_greek_letter(character: char) -> bool {
    matches!(
        character,
        '\u{370}'..='\u{373}'
            | '\u{375}'..='\u{377}'
            | '\u{37a}'..='\u{37d}'
            | '\u{37f}'
            | '\u{384}'
            | '\u{386}'
            | '\u{388}'..='\u{38a}'
            | '\u{38c}'
            | '\u{38e}'..='\u{3a1}'
            | '\u{3a3}'..='\u{3e1}'
            | '\u{3f0}'..='\u{3ff}'
            | '\u{1d26}'..='\u{1d2a}'
            | '\u{1d5d}'..='\u{1d61}'
            | '\u{1d66}'..='\u{1d6a}'
            | '\u{1dbf}'
            | '\u{1f00}'..='\u{1ffe}'
            | '\u{2126}'
            | '\u{ab65}'
            | '\u{10140}'..='\u{1018e}'
            | '\u{101a0}'
            | '\u{1d200}'..='\u{1d245}'
    ) && character.is_alphabetic()
}

/// The script a decomposed combining mark belongs to for folding: Hebrew
/// points and cantillation (not maqaf, paseq, sof pasuq or nun hafukha),
/// Arabic tashkil, Syriac vowels and points, or any mark on a Greek letter.
fn search_mark_script(mark: char, base: Option<char>) -> Option<MarkScripts> {
    match mark {
        '\u{591}'..='\u{5bd}'
        | '\u{5bf}'
        | '\u{5c1}'
        | '\u{5c2}'
        | '\u{5c4}'
        | '\u{5c5}'
        | '\u{5c7}' => Some(MarkScripts::HEBREW),
        '\u{64b}'..='\u{65f}' | '\u{670}' => Some(MarkScripts::ARABIC),
        '\u{730}'..='\u{74a}' => Some(MarkScripts::SYRIAC),
        _ if base.is_some_and(is_greek_letter) => Some(MarkScripts::GREEK),
        _ => None,
    }
}

/// The scripts a literal query folds: those it writes no marks in. A query
/// that writes a script's marks matches them faithfully.
fn search_mark_folds(query: &str) -> MarkScripts {
    let mut base = None;
    let mut folds = MarkScripts::ALL.0;
    for character in query.nfd() {
        if !is_combining_mark(character) {
            base = Some(character);
        } else if let Some(script) = search_mark_script(character, base) {
            folds &= !script.0;
        }
    }
    MarkScripts(folds)
}

/// Appends the search form of `cluster` to `output`: presentation ligatures
/// and long s folded, the marks of `folds` scripts attached to a base
/// character dropped (Latin and Cyrillic stay as written), and the result
/// composed. `folded` is scratch space reused across clusters.
///
/// Dropping marks from the canonical decomposition of the composed text
/// equals dropping them from the decomposition of the text itself, since
/// canonically equivalent strings share one NFD; the fold therefore streams
/// NFD, filter and NFC without composing twice.
fn push_search_cluster(
    output: &mut String,
    cluster: &str,
    folds: MarkScripts,
    folded: &mut String,
) {
    folded.clear();
    for character in cluster.chars() {
        push_search_character(folded, character);
    }
    if folds == MarkScripts::NONE {
        output.extend(folded.nfc());
        return;
    }
    let mut base = None;
    output.extend(
        folded
            .nfd()
            .filter(|&character| {
                if !is_combining_mark(character) {
                    base = Some(character);
                    return true;
                }
                !(base.is_some()
                    && search_mark_script(character, base)
                        .is_some_and(|script| folds.contains(script)))
            })
            .nfc(),
    );
}

/// Byte length of the search cluster at the start of `text`: a run of
/// marks, or one scalar with the Hangul jamo it composes with and the marks
/// after it. Composition never crosses a cluster boundary, so each cluster
/// normalizes on its own.
fn search_cluster_len(text: &str) -> usize {
    fn skip_one(text: &str, range: std::ops::RangeInclusive<char>) -> Option<&str> {
        let mut characters = text.chars();
        characters
            .next()
            .filter(|character| range.contains(character))
            .map(|_| characters.as_str())
    }
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return 0;
    };
    let mut rest = characters.as_str();
    if ('\u{1100}'..='\u{1112}').contains(&first) {
        if let Some(after_vowel) = skip_one(rest, '\u{1161}'..='\u{1175}') {
            rest = skip_one(after_vowel, '\u{11a8}'..='\u{11c2}').unwrap_or(after_vowel);
        }
    } else if ('\u{ac00}'..='\u{d7a3}').contains(&first) {
        rest = skip_one(rest, '\u{11a8}'..='\u{11c2}').unwrap_or(rest);
    }
    text.len() - rest.trim_start_matches(is_combining_mark).len()
}

/// Single-character Arabic letters that decompose to base + hamza/madda mark.
#[inline]
fn arabic_decomposing_base(character: char) -> Option<char> {
    match character {
        '\u{622}' | '\u{623}' | '\u{625}' => Some('\u{627}'),
        '\u{624}' => Some('\u{648}'),
        '\u{626}' => Some('\u{64a}'),
        '\u{6c0}' => Some('\u{6d5}'),
        '\u{6c2}' => Some('\u{6c1}'),
        '\u{6d3}' => Some('\u{6d2}'),
        _ => None,
    }
}

/// Fast combining-mark predicate, verified against `is_combining_mark` for all Unicode scalars.
#[inline]
fn is_combining_mark_fast(character: char) -> bool {
    if character < '\u{300}' || is_stable_starter(character) {
        return false;
    }
    if matches!(
        character,
        '\u{300}'..='\u{36f}'
            | '\u{591}'..='\u{5bd}'
            | '\u{5bf}'
            | '\u{5c1}'
            | '\u{5c2}'
            | '\u{5c4}'
            | '\u{5c5}'
            | '\u{5c7}'
            | '\u{64b}'..='\u{65f}'
            | '\u{670}'
            | '\u{730}'..='\u{74a}'
    ) {
        return true;
    }
    is_combining_mark(character)
}

/// Whether a single combining mark is dropped unconditionally when attached to `base`
/// under `folds` (and decomposes only to dropped marks).
#[inline]
fn is_fast_dropped_mark(mark: char, base_is_greek: bool, folds: MarkScripts) -> bool {
    match mark {
        '\u{591}'..='\u{5bd}'
        | '\u{5bf}'
        | '\u{5c1}'
        | '\u{5c2}'
        | '\u{5c4}'
        | '\u{5c5}'
        | '\u{5c7}' => folds.contains(MarkScripts::HEBREW),
        '\u{64b}'..='\u{65f}' | '\u{670}' => folds.contains(MarkScripts::ARABIC),
        '\u{730}'..='\u{74a}' => folds.contains(MarkScripts::SYRIAC),
        '\u{300}'..='\u{345}' if base_is_greek => folds.contains(MarkScripts::GREEK),
        _ => false,
    }
}

/// Single-mark Semitic points/vowels that are NFC_QC=Yes (never compose with a preceding starter)
/// and are not ligatures.
#[inline]
fn is_simple_nfc_semitic_mark(mark: char) -> bool {
    matches!(
        mark,
        '\u{591}'..='\u{5bd}'
            | '\u{5bf}'
            | '\u{5c1}'
            | '\u{5c2}'
            | '\u{5c4}'
            | '\u{5c5}'
            | '\u{5c7}'
            | '\u{64b}'..='\u{652}'
            | '\u{656}'..='\u{65f}'
            | '\u{670}'
            | '\u{730}'..='\u{74a}'
    )
}

/// Lookup tables for single-scalar Greek mark folding (`0370..=03FF` and `1F00..=1FFF`),
/// built once via `push_search_cluster` so they stay bit-identical to the general normalizer.
/// `Some(c)` means the scalar folds to the single character `c` (possibly itself);
/// `None` defers to `push_search_cluster` (e.g. multi-scalar expansions).
struct GreekFoldTables {
    basic: [Option<char>; 144],    // U+0370..=U+03FF
    extended: [Option<char>; 256], // U+1F00..=U+1FFF
}

fn greek_fold_tables() -> &'static GreekFoldTables {
    static TABLES: OnceLock<GreekFoldTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut basic = [None; 144];
        let mut extended = [None; 256];
        let mut out = String::new();
        let mut scratch = String::new();
        let mut buf = [0u8; 4];
        let mut compute = |code: u32| -> Option<char> {
            let ch = char::from_u32(code)?;
            out.clear();
            push_search_cluster(
                &mut out,
                ch.encode_utf8(&mut buf),
                MarkScripts::GREEK,
                &mut scratch,
            );
            let mut chars = out.chars();
            let first = chars.next()?;
            chars.next().is_none().then_some(first)
        };
        for (i, slot) in basic.iter_mut().enumerate() {
            *slot = compute(0x0370 + i as u32);
        }
        for (i, slot) in extended.iter_mut().enumerate() {
            *slot = compute(0x1f00 + i as u32);
        }
        GreekFoldTables { basic, extended }
    })
}

#[inline]
fn greek_single_fold(character: char) -> Option<char> {
    let code = u32::from(character);
    if (0x0370..=0x03ff).contains(&code) {
        greek_fold_tables().basic[(code - 0x0370) as usize]
    } else if (0x1f00..=0x1fff).contains(&code) {
        greek_fold_tables().extended[(code - 0x1f00) as usize]
    } else {
        None
    }
}

/// Whether `character` may be or carry a mark `fold_search_marks` drops.
#[inline]
fn may_fold_search_mark(character: char, folds: MarkScripts) -> bool {
    match character {
        // Arabic letters that decompose to a hamza or madda above or below.
        '\u{622}'..='\u{626}' | '\u{6c0}' | '\u{6c2}' | '\u{6d3}' => {
            folds.contains(MarkScripts::ARABIC)
        }
        _ if is_stable_starter(character) => false,
        _ => match search_mark_script(character, None) {
            Some(script) => folds.contains(script),
            None => {
                folds.contains(MarkScripts::GREEK)
                    && (is_combining_mark_fast(character)
                        || is_nfd_quick(std::iter::once(character)) != IsNormalized::Yes)
            }
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NormalizedSpan {
    norm_start: u32,
    norm_end: u32,
    orig_start: u32,
    orig_end: u32,
}

#[cfg(test)]
impl PartialEq<(std::ops::Range<usize>, std::ops::Range<usize>)> for NormalizedSpan {
    fn eq(&self, other: &(std::ops::Range<usize>, std::ops::Range<usize>)) -> bool {
        self.norm_start as usize == other.0.start
            && self.norm_end as usize == other.0.end
            && self.orig_start as usize == other.1.start
            && self.orig_end as usize == other.1.end
    }
}

/// Only changed composition spans need a mapping back to original bytes.
#[derive(Debug)]
struct NormalizedText {
    text: String,
    spans: Vec<NormalizedSpan>,
}

/// Decodes the non-ASCII UTF-8 scalar at `pos` (`bytes[pos] >= 0x80`).
/// Fast-paths 2-byte sequences (Latin-1/Ext, basic Greek, Cyrillic, Hebrew, Arabic, Syriac).
#[inline(always)]
fn decode_non_ascii_at(value: &str, bytes: &[u8], pos: usize) -> (char, usize) {
    let b0 = bytes[pos];
    if b0 < 0xe0 {
        let code = (u32::from(b0 & 0x1f) << 6) | u32::from(bytes[pos + 1] & 0x3f);
        return (char::from_u32(code).unwrap(), 2);
    }
    let ch = value[pos..].chars().next().unwrap();
    (ch, ch.len_utf8())
}

impl NormalizedText {
    /// Single-pass normalizer with zero double UTF-8 decoding and fast paths for
    /// untouched stable starters, dropped Semitic/Greek combining marks, Arabic
    /// hamza/madda letters, precomposed Greek letters, and ligatures.
    fn new(value: &str, folds: MarkScripts, scratch: &mut String) -> Self {
        let mut normalized = Self {
            text: String::with_capacity(value.len()),
            spans: Vec::new(),
        };
        let bytes = value.as_bytes();
        let len = bytes.len();
        let mut copied = 0usize;
        let mut pos = 0usize;
        let mut next_cached: Option<(char, usize)> = None;
        let fold_arabic = folds.contains(MarkScripts::ARABIC);
        let fold_greek = folds.contains(MarkScripts::GREEK);

        while pos < len {
            let (c0, c0_len) = match next_cached.take() {
                Some(cached) => cached,
                None if bytes[pos] < 0x80 => {
                    let Some(rel) = bytes[pos..].iter().position(|&b| b >= 0x80) else {
                        break;
                    };
                    let non_ascii = pos + rel;
                    let (c, clen) = decode_non_ascii_at(value, bytes, non_ascii);
                    // Only back up to the preceding ASCII char if the non-ASCII scalar is a
                    // combining mark that could attach to it (e.g. `e\u{301}`).
                    if non_ascii > pos && is_combining_mark_fast(c) {
                        pos = non_ascii - 1;
                        next_cached = Some((c, clen));
                        (bytes[pos] as char, 1)
                    } else {
                        pos = non_ascii;
                        (c, clen)
                    }
                }
                None => decode_non_ascii_at(value, bytes, pos),
            };
            let next_pos = pos + c0_len;

            // Hangul Jamo / syllables can compose across non-mark boundaries: use the general path.
            if matches!(c0, '\u{1100}'..='\u{1112}' | '\u{ac00}'..='\u{d7a3}') {
                next_cached = None;
                let cluster_end = pos + search_cluster_len(&value[pos..]);
                let original = &value[pos..cluster_end];
                if !is_search_normalized(original, folds) {
                    normalized.text.push_str(&value[copied..pos]);
                    let normalized_start = normalized.text.len();
                    push_search_cluster(&mut normalized.text, original, folds, scratch);
                    if &normalized.text[normalized_start..] != original {
                        normalized.spans.push(NormalizedSpan {
                            norm_start: normalized_start as u32,
                            norm_end: normalized.text.len() as u32,
                            orig_start: pos as u32,
                            orig_end: cluster_end as u32,
                        });
                    }
                    copied = cluster_end;
                }
                pos = cluster_end;
                continue;
            }

            // Decode the next scalar at most once; if it is not a combining mark, carry it
            // directly to the next outer iteration.
            let peek = match next_cached.take() {
                Some(cached) => Some(cached),
                None if next_pos < len && bytes[next_pos] >= 0x80 => {
                    Some(decode_non_ascii_at(value, bytes, next_pos))
                }
                None => None,
            };
            let Some((first_mark, first_mark_len)) =
                peek.filter(|&(c, _)| is_combining_mark_fast(c))
            else {
                next_cached = peek;
                // Single-scalar cluster fast paths.
                if is_stable_starter(c0) && !(fold_arabic && matches!(c0, '\u{622}'..='\u{626}')) {
                    pos = next_pos;
                    continue;
                }
                if let Some(replacement) = fold_search_ligature(c0) {
                    normalized.text.push_str(&value[copied..pos]);
                    let norm_start = normalized.text.len();
                    normalized.text.push_str(replacement);
                    normalized.spans.push(NormalizedSpan {
                        norm_start: norm_start as u32,
                        norm_end: normalized.text.len() as u32,
                        orig_start: pos as u32,
                        orig_end: next_pos as u32,
                    });
                    copied = next_pos;
                    pos = next_pos;
                    continue;
                }
                if fold_arabic {
                    if let Some(base) = arabic_decomposing_base(c0) {
                        normalized.text.push_str(&value[copied..pos]);
                        let norm_start = normalized.text.len();
                        normalized.text.push(base);
                        normalized.spans.push(NormalizedSpan {
                            norm_start: norm_start as u32,
                            norm_end: normalized.text.len() as u32,
                            orig_start: pos as u32,
                            orig_end: next_pos as u32,
                        });
                        copied = next_pos;
                        pos = next_pos;
                        continue;
                    }
                }
                if fold_greek {
                    if let Some(folded) = greek_single_fold(c0) {
                        if folded != c0 {
                            normalized.text.push_str(&value[copied..pos]);
                            let norm_start = normalized.text.len();
                            normalized.text.push(folded);
                            normalized.spans.push(NormalizedSpan {
                                norm_start: norm_start as u32,
                                norm_end: normalized.text.len() as u32,
                                orig_start: pos as u32,
                                orig_end: next_pos as u32,
                            });
                            copied = next_pos;
                        }
                        pos = next_pos;
                        continue;
                    }
                }
                let original = &value[pos..next_pos];
                if !is_search_normalized(original, folds) {
                    normalized.text.push_str(&value[copied..pos]);
                    let normalized_start = normalized.text.len();
                    push_search_cluster(&mut normalized.text, original, folds, scratch);
                    if &normalized.text[normalized_start..] != original {
                        normalized.spans.push(NormalizedSpan {
                            norm_start: normalized_start as u32,
                            norm_end: normalized.text.len() as u32,
                            orig_start: pos as u32,
                            orig_end: next_pos as u32,
                        });
                    }
                    copied = next_pos;
                }
                pos = next_pos;
                continue;
            };

            // Multi-scalar cluster: `c0` followed by `first_mark` and any further combining marks.
            let stable_base = is_stable_starter(c0) && !matches!(c0, '\u{622}'..='\u{626}');
            let arab_base = if fold_arabic {
                arabic_decomposing_base(c0)
            } else {
                None
            };
            let greek_base = if fold_greek && !stable_base && arab_base.is_none() {
                greek_single_fold(c0).filter(|&b| is_greek_letter(b))
            } else {
                None
            };
            let base_is_greek = greek_base.is_some() || (stable_base && is_greek_letter(c0));

            let mut cluster_end = next_pos + first_mark_len;
            let mut all_dropped = (stable_base || arab_base.is_some() || greek_base.is_some())
                && is_fast_dropped_mark(first_mark, base_is_greek, folds);
            let mut mark_count = 1usize;
            while cluster_end < len && bytes[cluster_end] >= 0x80 {
                let (m, mlen) = decode_non_ascii_at(value, bytes, cluster_end);
                if !is_combining_mark_fast(m) {
                    next_cached = Some((m, mlen));
                    break;
                }
                mark_count += 1;
                if all_dropped && !is_fast_dropped_mark(m, base_is_greek, folds) {
                    all_dropped = false;
                }
                cluster_end += mlen;
            }

            if all_dropped {
                if stable_base {
                    // Copy preceding untouched prefix + `c0` in one slice, skip the dropped marks.
                    normalized.text.push_str(&value[copied..next_pos]);
                    let norm_end = normalized.text.len();
                    normalized.spans.push(NormalizedSpan {
                        norm_start: (norm_end - c0_len) as u32,
                        norm_end: norm_end as u32,
                        orig_start: pos as u32,
                        orig_end: cluster_end as u32,
                    });
                    copied = cluster_end;
                    pos = cluster_end;
                    continue;
                }
                if let Some(base) = arab_base.or(greek_base) {
                    normalized.text.push_str(&value[copied..pos]);
                    let norm_start = normalized.text.len();
                    normalized.text.push(base);
                    normalized.spans.push(NormalizedSpan {
                        norm_start: norm_start as u32,
                        norm_end: normalized.text.len() as u32,
                        orig_start: pos as u32,
                        orig_end: cluster_end as u32,
                    });
                    copied = cluster_end;
                    pos = cluster_end;
                    continue;
                }
            }

            // Single kept Semitic mark on a non-decomposing stable starter (already NFC, never folded).
            if stable_base
                && mark_count == 1
                && is_simple_nfc_semitic_mark(first_mark)
                && !is_fast_dropped_mark(first_mark, base_is_greek, folds)
                && !(fold_greek && base_is_greek)
            {
                pos = cluster_end;
                continue;
            }

            let original = &value[pos..cluster_end];
            if !is_search_normalized(original, folds) {
                normalized.text.push_str(&value[copied..pos]);
                let normalized_start = normalized.text.len();
                push_search_cluster(&mut normalized.text, original, folds, scratch);
                if &normalized.text[normalized_start..] != original {
                    normalized.spans.push(NormalizedSpan {
                        norm_start: normalized_start as u32,
                        norm_end: normalized.text.len() as u32,
                        orig_start: pos as u32,
                        orig_end: cluster_end as u32,
                    });
                }
                copied = cluster_end;
            }
            pos = cluster_end;
        }
        normalized.text.push_str(&value[copied..]);
        normalized
    }

    /// Whether a hyphen ended a line of the page at this offset.
    fn line_broken_at(&self, offset: usize) -> bool {
        let first = self
            .spans
            .partition_point(|span| (span.norm_start as usize) < offset);
        self.spans[first..]
            .iter()
            .take_while(|span| span.norm_start as usize == offset)
            .any(|span| span.norm_end == span.norm_start)
    }

    fn original_byte_range(&self, start: usize, end: usize) -> (usize, usize) {
        let original_offset = |offset: usize, end_boundary: bool| {
            let offset32 = offset as u32;
            let index = self.spans.partition_point(|span| {
                if end_boundary {
                    span.norm_start < offset32
                } else {
                    span.norm_start <= offset32
                }
            });
            self.spans
                .get(index.wrapping_sub(1))
                .map_or(offset, |span| {
                    let norm_end = span.norm_end as usize;
                    if offset >= norm_end {
                        span.orig_end as usize + (offset - norm_end)
                    } else if end_boundary {
                        span.orig_end as usize
                    } else {
                        span.orig_start as usize
                    }
                })
        };
        (original_offset(start, false), original_offset(end, true))
    }

    /// Shrinks the buffers to their contents and answers their heap size.
    fn shrink_to_heap_bytes(&mut self) -> usize {
        self.text.shrink_to_fit();
        self.spans.shrink_to_fit();
        self.text.capacity() + std::mem::size_of_val(self.spans.as_slice())
    }
}

const BLOOM_WORDS: usize = 64;
const BLOOM_BITS_MASK: u32 = (BLOOM_WORDS as u32 * 64) - 1;
const BLOOM_HEAP_BYTES: usize = BLOOM_WORDS * std::mem::size_of::<u64>();
const PAGE_META_INIT: u8 = 1 << 7;
const PAGE_META_NEEDS_BASE_NORM: u8 = 1 << 4;

/// Maps any Unicode scalar to a single canonical representative such that
/// whenever Rust `regex` `(?i)` considers two scalars equal, they map to the
/// same `u32`. Verified exhaustively over all Unicode scalars in `tests.rs`.
#[inline]
fn bloom_fold_char(character: char) -> u32 {
    if character.is_ascii() {
        return character.to_ascii_lowercase() as u32;
    }
    let folded = match character {
        // Multi-way / alternate simple case-folding equivalence classes.
        '\u{0130}' | '\u{0131}' => 'i',
        '\u{017f}' => 's',
        '\u{0345}' => '\u{03b9}',
        '\u{00b5}' => '\u{03bc}',
        '\u{03c2}' => '\u{03c3}',
        '\u{03d0}' => '\u{03b2}',
        '\u{03d1}' => '\u{03b8}',
        '\u{03d5}' => '\u{03c6}',
        '\u{03d6}' => '\u{03c0}',
        '\u{03f0}' => '\u{03ba}',
        '\u{03f1}' => '\u{03c1}',
        '\u{03f5}' => '\u{03b5}',
        '\u{1e9b}' => '\u{1e61}',
        '\u{1fbe}' => '\u{03b9}',
        '\u{2126}' => '\u{03c9}',
        '\u{212a}' => 'k',
        '\u{212b}' => '\u{00e5}',
        '\u{1c80}' => '\u{0432}',
        '\u{1c81}' => '\u{0434}',
        '\u{1c82}' => '\u{043e}',
        '\u{1c83}' => '\u{0441}',
        '\u{1c84}' | '\u{1c85}' => '\u{0442}',
        '\u{1c86}' => '\u{044a}',
        '\u{1c87}' => '\u{0463}',
        '\u{1c88}' => '\u{a64b}',
        '\u{1c89}' | '\u{1c8a}' => '\u{1c8a}',
        '\u{1e9e}' => '\u{00df}',
        '\u{a7cb}' => '\u{0264}',
        '\u{a7cc}' | '\u{a7cd}' => '\u{a7cd}',
        _ => {
            let mut lower = character.to_lowercase();
            let first = lower.next().unwrap_or(character);
            if lower.next().is_none() {
                first
            } else {
                character
            }
        }
    };
    folded as u32
}

#[inline]
fn trigram_bits(c0: u32, c1: u32, c2: u32) -> (usize, usize) {
    let mut hash =
        c0.wrapping_mul(0x9e37_79b1) ^ c1.wrapping_mul(0x85eb_ca77) ^ c2.wrapping_mul(0xc2b2_ae3d);
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x27d4_eb2d);
    hash ^= hash >> 15;
    let b0 = (hash & BLOOM_BITS_MASK) as usize;
    let b1 = ((hash >> 12) & BLOOM_BITS_MASK) as usize;
    (b0, b1)
}

/// Sets the bits of each trigram of consecutive bloom keys; whitespace ends a
/// run.
#[derive(Default)]
struct TrigramRun {
    run: usize,
    c0: u32,
    c1: u32,
}

impl TrigramRun {
    #[inline]
    fn push(&mut self, key: Option<u32>, bits: &mut [u64; BLOOM_WORDS]) {
        let Some(c2) = key else {
            self.run = 0;
            return;
        };
        if self.run >= 2 {
            let (b0, b1) = trigram_bits(self.c0, self.c1, c2);
            bits[b0 >> 6] |= 1u64 << (b0 & 63);
            bits[b1 >> 6] |= 1u64 << (b1 & 63);
        }
        self.c0 = self.c1;
        self.c1 = c2;
        self.run += 1;
    }
}

/// Emits the bloom keys of `character`: its canonical decomposition without
/// combining marks, each scalar case-folded, and `None` for whitespace.
///
/// The page folds matchers search differ only in the marks they drop and in
/// composition, so they share one key sequence, and the keys of any match
/// are a contiguous run of it.
#[inline]
fn emit_bloom_keys(character: char, emit: &mut impl FnMut(Option<u32>)) {
    if character.is_ascii() {
        emit((!character.is_whitespace()).then(|| character.to_ascii_lowercase() as u32));
        return;
    }
    decompose_canonical(character, |part| {
        if part.is_whitespace() {
            emit(None);
        } else if !is_combining_mark(part) {
            emit(Some(bloom_fold_char(part)));
        }
    });
}

const ASCII_BLOOM_WHITESPACE: u32 = u32::MAX;

const ASCII_BLOOM_KEY: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut b = 0usize;
    while b < 256 {
        table[b] = if b == b' ' as usize
            || b == b'\t' as usize
            || b == b'\n' as usize
            || b == 0x0b
            || b == 0x0c
            || b == b'\r' as usize
        {
            ASCII_BLOOM_WHITESPACE
        } else if b >= b'A' as usize && b <= b'Z' as usize {
            (b + 32) as u32
        } else {
            b as u32
        };
        b += 1;
    }
    table
};

fn build_page_bloom(text: &str) -> Box<[u64; BLOOM_WORDS]> {
    let mut bits = Box::new([0u64; BLOOM_WORDS]);
    if text.is_ascii() {
        let mut run = 0usize;
        let mut c0 = 0u32;
        let mut c1 = 0u32;
        for &byte in text.as_bytes() {
            let key = ASCII_BLOOM_KEY[byte as usize];
            if key == ASCII_BLOOM_WHITESPACE {
                run = 0;
                continue;
            }
            if run >= 2 {
                let (b0, b1) = trigram_bits(c0, c1, key);
                bits[b0 >> 6] |= 1u64 << (b0 & 63);
                bits[b1 >> 6] |= 1u64 << (b1 & 63);
            }
            c0 = c1;
            c1 = key;
            run += 1;
        }
        return bits;
    }
    let mut run = TrigramRun::default();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 {
            let key = ASCII_BLOOM_KEY[b as usize];
            run.push((key != ASCII_BLOOM_WHITESPACE).then_some(key), &mut bits);
            pos += 1;
            continue;
        }
        let (character, clen) = decode_non_ascii_at(text, bytes, pos);
        pos += clen;
        match character {
            // Caseless, non-decomposing, non-whitespace Hebrew, Arabic, and Syriac letters
            // (excluding U+0711 Syriac superscript alaph, which is a combining mark).
            '\u{5d0}'..='\u{5ea}'
            | '\u{620}'..='\u{621}'
            | '\u{627}'..='\u{64a}'
            | '\u{710}'
            | '\u{712}'..='\u{72f}' => {
                run.push(Some(character as u32), &mut bits);
            }
            // Semitic combining marks produce no bloom keys.
            '\u{591}'..='\u{5bd}'
            | '\u{5bf}'
            | '\u{5c1}'
            | '\u{5c2}'
            | '\u{5c4}'
            | '\u{5c5}'
            | '\u{5c7}'
            | '\u{64b}'..='\u{65f}'
            | '\u{670}'
            | '\u{730}'..='\u{74a}' => {}
            _ => emit_bloom_keys(character, &mut |key| run.push(key, &mut bits)),
        }
    }
    bits
}

/// Inspects which scripts' marks and base normalizations are present on a page
/// in one linear pass without running NFD over stable starters.
fn scan_page_meta(text: &str) -> u8 {
    if text.is_ascii() {
        return PAGE_META_INIT;
    }
    let mut marks = 0u8;
    let mut needs_base = false;
    let mut last_class = 0u8;
    let mut base: Option<char> = None;
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b < 0x80 {
            last_class = 0;
            base = Some(b as char);
            pos += 1;
            continue;
        }
        let (character, clen) = decode_non_ascii_at(text, bytes, pos);
        pos += clen;
        if is_stable_starter(character) {
            last_class = 0;
            if matches!(character, '\u{622}'..='\u{626}') {
                marks |= MarkScripts::ARABIC.0;
                base = arabic_decomposing_base(character);
            } else {
                base = Some(character);
            }
            continue;
        }
        // Presentation forms can expand into letters with harakat or hamza.
        if arabic_presentation(character) {
            marks |= MarkScripts::ARABIC.0;
        }
        if !needs_base {
            let class = canonical_combining_class(character);
            if (class != 0 && last_class > class)
                || arabic_presentation(character)
                || fold_search_ligature(character).is_some()
                || is_nfc_quick(std::iter::once(character)) != IsNormalized::Yes
            {
                needs_base = true;
            }
            last_class = class;
        }
        match character {
            '\u{6c0}' | '\u{6c2}' | '\u{6d3}' => {
                marks |= MarkScripts::ARABIC.0;
                base = arabic_decomposing_base(character);
            }
            '\u{591}'..='\u{5bd}'
            | '\u{5bf}'
            | '\u{5c1}'
            | '\u{5c2}'
            | '\u{5c4}'
            | '\u{5c5}'
            | '\u{5c7}' => {
                marks |= MarkScripts::HEBREW.0;
            }
            '\u{64b}'..='\u{65f}' | '\u{670}' => {
                marks |= MarkScripts::ARABIC.0;
            }
            '\u{730}'..='\u{74a}' => {
                marks |= MarkScripts::SYRIAC.0;
            }
            _ if is_combining_mark_fast(character) => {
                if base.is_some_and(is_greek_letter) {
                    marks |= MarkScripts::GREEK.0;
                }
            }
            _ => {
                // Decompose any remaining non-stable scalar (e.g. precomposed Greek/Latin/Hebrew
                // presentation forms) so mark presence matches `search_mark_folds` bit-for-bit.
                decompose_canonical(character, |part| {
                    if !is_combining_mark_fast(part) {
                        base = Some(part);
                    } else if let Some(script) = search_mark_script(part, base) {
                        marks |= script.0;
                    }
                });
            }
        }
    }
    let mut flags = PAGE_META_INIT | marks;
    if needs_base {
        flags |= PAGE_META_NEEDS_BASE_NORM;
    }
    flags
}

struct QueryBloom {
    masks: Vec<(u8, u64)>,
}

impl QueryBloom {
    /// The trigrams of the longest key prefix every match of `pattern`
    /// starts with, parsed with the matcher's case folding.
    fn from_regex(pattern: &str, case_insensitive: bool) -> Option<Self> {
        let hir = regex_syntax::ParserBuilder::new()
            .case_insensitive(case_insensitive)
            .build()
            .parse(pattern)
            .ok()?;
        // Each literal is the exact text of a match prefix, case variants
        // included, so only the shared keys of all of them are required.
        let prefixes = regex_syntax::hir::literal::Extractor::new().extract(&hir);
        let mut common: Option<Vec<Option<u32>>> = None;
        for literal in prefixes.literals()? {
            let bytes = literal.as_bytes();
            let text = match std::str::from_utf8(bytes) {
                Ok(text) => text,
                // A length limit may cut the last scalar.
                Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
            };
            let mut keys = Vec::new();
            for character in text.chars() {
                emit_bloom_keys(character, &mut |key| keys.push(key));
            }
            common = Some(match common {
                None => keys,
                Some(mut prefix) => {
                    let shared = prefix.iter().zip(&keys).take_while(|(a, b)| a == b).count();
                    prefix.truncate(shared);
                    prefix
                }
            });
        }
        Self::from_keys(common?)
    }

    /// The trigrams of literal query tokens, which a match spells with any
    /// member of each scalar's case class.
    fn from_tokens<'a>(
        tokens: impl IntoIterator<Item = &'a str>,
        case_insensitive: bool,
    ) -> Option<Self> {
        let mut keys = Vec::new();
        for token in tokens {
            keys.push(None);
            for character in token.chars() {
                // Iota's case class holds the combining ypogegrammeni, which
                // has no key, so a case-insensitive iota ends the run.
                if case_insensitive && bloom_fold_char(character) == 0x3b9 {
                    keys.push(None);
                } else {
                    emit_bloom_keys(character, &mut |key| keys.push(key));
                }
            }
        }
        Self::from_keys(keys)
    }

    fn from_keys(keys: Vec<Option<u32>>) -> Option<Self> {
        let mut words = [0u64; BLOOM_WORDS];
        let mut run = TrigramRun::default();
        for key in keys {
            run.push(key, &mut words);
        }
        let masks: Vec<(u8, u64)> = words
            .iter()
            .enumerate()
            .filter_map(|(idx, &mask)| (mask != 0).then_some((idx as u8, mask)))
            .collect();
        (!masks.is_empty()).then_some(Self { masks })
    }

    #[inline]
    fn matches(&self, page_bloom: &[u64; BLOOM_WORDS]) -> bool {
        self.masks
            .iter()
            .all(|&(word, mask)| (page_bloom[word as usize] & mask) == mask)
    }
}

struct PageBlooms {
    meta: Vec<u8>,
    blooms: Vec<Option<Box<[u64; BLOOM_WORDS]>>>,
    base_folds: Vec<Option<Option<NormalizedText>>>,
}

impl PageBlooms {
    fn new(record_count: usize) -> Self {
        let mut blooms = Vec::new();
        blooms.resize_with(record_count, || None);
        let mut base_folds = Vec::new();
        base_folds.resize_with(record_count, || None);
        Self {
            meta: vec![0; record_count],
            blooms,
            base_folds,
        }
    }

    fn ensure_meta(&mut self, record_index: usize, text: &str) -> u8 {
        let existing = self.meta[record_index];
        if existing & PAGE_META_INIT != 0 {
            return existing;
        }
        let scanned = scan_page_meta(text);
        self.meta[record_index] = scanned;
        scanned
    }

    fn ensure_bloom(
        &mut self,
        record_index: usize,
        folded_all_text: &str,
        can_store: bool,
    ) -> bool {
        if self.blooms[record_index].is_some() || !can_store {
            return false;
        }
        self.blooms[record_index] = Some(build_page_bloom(folded_all_text));
        true
    }

    fn base_fold<'a>(
        &'a mut self,
        record_index: usize,
        text: &str,
        scratch: &mut String,
        remaining_bytes: &mut usize,
        uncached: &'a mut Option<NormalizedText>,
    ) -> Option<&'a NormalizedText> {
        let meta = self.ensure_meta(record_index, text);
        if meta & PAGE_META_NEEDS_BASE_NORM == 0 {
            return None;
        }
        if self.base_folds[record_index].is_none() {
            let mut folded = NormalizedText::new(text, MarkScripts::NONE, scratch);
            let bytes = folded.shrink_to_heap_bytes();
            if bytes > *remaining_bytes {
                *uncached = Some(folded);
                return uncached.as_ref();
            }
            *remaining_bytes -= bytes;
            self.base_folds[record_index] = Some(Some(folded));
        }
        self.base_folds[record_index]
            .as_ref()
            .and_then(Option::as_ref)
    }
}

/// The fold of every literal query that writes no marks, `MarkScripts::ALL`,
/// for each page of one index: computed when a search first reads the page
/// and kept while within a byte budget.
struct PageFolds {
    /// `None` until computed; `Some(None)` for a page the fold leaves as is.
    pages: Vec<Option<Option<NormalizedText>>>,
    remaining_bytes: usize,
}

impl PageFolds {
    /// The folded `text` of page `record_index`, kept for later searches when
    /// it fits the budget and returned through `uncached` otherwise.
    fn fold<'a>(
        &'a mut self,
        record_index: usize,
        text: &str,
        scratch: &mut String,
        uncached: &'a mut Option<NormalizedText>,
    ) -> Option<&'a NormalizedText> {
        if self.pages[record_index].is_none() {
            let mut folded = needs_normalization(text, MarkScripts::ALL)
                .then(|| NormalizedText::new(text, MarkScripts::ALL, scratch));
            let bytes = folded
                .as_mut()
                .map_or(0, NormalizedText::shrink_to_heap_bytes);
            if bytes > self.remaining_bytes {
                *uncached = folded;
                return uncached.as_ref();
            }
            self.remaining_bytes -= bytes;
            self.pages[record_index] = Some(folded);
        }
        self.pages[record_index].as_ref().and_then(Option::as_ref)
    }
}

/// Scalars that are their own composition, combine with nothing before them
/// and start a new combining sequence: Latin, unaccented Greek, Cyrillic,
/// Hebrew, Arabic and Syriac letters, kana, CJK ideographs and Hangul
/// syllables, but not long s.
#[inline]
fn is_stable_starter(character: char) -> bool {
    matches!(
        character,
        '\0'..='\u{ac}'
            | '\u{ae}'..='\u{17e}'
            | '\u{180}'..='\u{2ff}'
            | '\u{391}'..='\u{3a1}'
            | '\u{3a3}'..='\u{3a9}'
            | '\u{3b1}'..='\u{3c9}'
            | '\u{400}'..='\u{482}'
            | '\u{48a}'..='\u{52f}'
            | '\u{5d0}'..='\u{5ea}'
            | '\u{620}'..='\u{64a}'
            | '\u{710}'
            | '\u{712}'..='\u{72f}'
            | '\u{3041}'..='\u{3096}'
            | '\u{30a1}'..='\u{30fa}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7a3}'
    )
}

/// Whether `text` is already composed and free of search folds, including
/// marks of the `folds` scripts: the NFC quick check answering yes, with
/// stable starters taking its ASCII path.
fn is_search_normalized(text: &str, folds: MarkScripts) -> bool {
    let mut last_class = 0;
    for character in text.chars() {
        if folds != MarkScripts::NONE && may_fold_search_mark(character, folds) {
            return false;
        }
        if is_stable_starter(character) {
            last_class = 0;
            continue;
        }
        let class = canonical_combining_class(character);
        if (class != 0 && last_class > class)
            || arabic_presentation(character)
            || fold_search_ligature(character).is_some()
            || is_nfc_quick(std::iter::once(character)) != IsNormalized::Yes
        {
            return false;
        }
        last_class = class;
    }
    true
}

/// Most page text is already composed and free of ligatures, so matching can
/// run on it directly and keep its offsets.
fn needs_normalization(text: &str, folds: MarkScripts) -> bool {
    !text.is_ascii() && !is_search_normalized(text, folds)
}

fn contains_unsegmented_script(value: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").ok())
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(value))
}

struct WordCharTable {
    bmp: Box<[u64; 1024]>,
    non_bmp: Vec<(u32, u32)>,
}

fn word_char_table() -> &'static WordCharTable {
    static TABLE: OnceLock<WordCharTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let hir = regex_syntax::Parser::new()
            .parse(&format!("[{WORD_CHARACTER_CLASS}]"))
            .expect("word character class is valid");
        let mut bmp = Box::new([0u64; 1024]);
        let mut non_bmp = Vec::new();
        if let regex_syntax::hir::HirKind::Class(regex_syntax::hir::Class::Unicode(class)) =
            hir.into_kind()
        {
            for range in class.iter() {
                let start = u32::from(range.start());
                let end = u32::from(range.end());
                if start <= 0xffff {
                    let bmp_end = end.min(0xffff);
                    for code in start..=bmp_end {
                        bmp[(code >> 6) as usize] |= 1u64 << (code & 63);
                    }
                }
                if end > 0xffff {
                    non_bmp.push((start.max(0x10000), end));
                }
            }
        }
        WordCharTable { bmp, non_bmp }
    })
}

#[inline]
fn is_word_character(character: char) -> bool {
    if character.is_ascii() {
        return character.is_ascii_alphanumeric() || matches!(character, '_' | '\'');
    }
    let code = u32::from(character);
    let table = word_char_table();
    if code <= 0xffff {
        return (table.bmp[(code >> 6) as usize] & (1u64 << (code & 63))) != 0;
    }
    table
        .non_bmp
        .binary_search_by(|&(start, end)| {
            if code < start {
                std::cmp::Ordering::Greater
            } else if code > end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Exact UTF-16 code unit length of valid UTF-8 `text`.
/// Every 1..=3-byte UTF-8 scalar is 1 UTF-16 unit; every 4-byte scalar (`>= 0xF0`) is 2.
#[inline]
fn utf16_len(text: &str) -> usize {
    let mut units = 0usize;
    for &byte in text.as_bytes() {
        units += usize::from((byte & 0xc0) != 0x80) + usize::from(byte >= 0xf0);
    }
    units
}

/// Auto-vectorizable 16-byte first+last byte ASCII case-insensitive search for literals
/// of length >= 3 (where `regex` cannot expand all `2^N` case variants into Teddy/memmem).
/// `needle_lo` must be pure ASCII with all ASCII letters lowercased.
#[inline]
fn find_bytes_ascii_ci(haystack: &[u8], needle_lo: &[u8]) -> Option<usize> {
    let m = needle_lo.len();
    if m < 2 || m > haystack.len() {
        return None;
    }
    let b0 = needle_lo[0];
    let m0 = if b0.is_ascii_lowercase() { 0x20u8 } else { 0u8 };
    let last_off = m - 1;
    let b1 = needle_lo[last_off];
    let m1 = if b1.is_ascii_lowercase() { 0x20u8 } else { 0u8 };
    let tail = &needle_lo[1..last_off];
    let limit = haystack.len() - m + 1;
    let mut i = 0usize;
    while i + 16 <= limit {
        let c0: &[u8; 16] = haystack[i..i + 16].try_into().unwrap();
        let c1: &[u8; 16] = haystack[i + last_off..i + last_off + 16]
            .try_into()
            .unwrap();
        let mut hit = false;
        for j in 0..16 {
            hit |= ((c0[j] | m0) == b0) & ((c1[j] | m1) == b1);
        }
        if hit {
            for j in 0..16 {
                if (c0[j] | m0) == b0
                    && (c1[j] | m1) == b1
                    && haystack[i + j + 1..i + j + last_off].eq_ignore_ascii_case(tail)
                {
                    return Some(i + j);
                }
            }
        }
        i += 16;
    }
    while i < limit {
        if (haystack[i] | m0) == b0
            && (haystack[i + last_off] | m1) == b1
            && haystack[i + 1..i + last_off].eq_ignore_ascii_case(tail)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

enum MatchKind {
    /// Short pure-ASCII case-insensitive single-token literal (`len <= 2`) compiled with
    /// `.unicode(false)` so `regex` uses its runtime AVX2/NEON/SIMD128 Teddy prefilter.
    ShortAsciiCi {
        ascii_regex: Regex,
        fallback_pattern: Option<String>,
        fallback_regex: OnceLock<Regex>,
    },
    /// Pure ASCII case-insensitive single-token literal (`len >= 3`) on normalized text.
    /// Normalized text never contains `\u{17f}` (`ſ` -> `s`) or `\u{212a}` (`K` -> `K`), so
    /// only queries containing `'i'` need a lazy Unicode regex fallback on non-ASCII haystacks
    /// (for `İ`/`ı`).
    AsciiCi {
        needle_lo: Vec<u8>,
        fallback_pattern: Option<String>,
        fallback_regex: OnceLock<Regex>,
    },
    Regex(Regex),
}

/// One word of a literal query as a pattern, and how many `(-?)` groups it has:
/// a hyphen after a letter or digit may have ended a line.
fn word_pattern(word: &str) -> (String, usize) {
    let mut pattern = String::with_capacity(word.len());
    let mut hyphens = 0;
    let mut previous = None;
    for character in word.chars() {
        if character == '-' && previous.is_some_and(is_word_character) {
            pattern.push_str("(-?)");
            hyphens += 1;
        } else {
            pattern.push_str(&regex::escape(character.encode_utf8(&mut [0; 4])));
        }
        previous = Some(character);
    }
    (pattern, hyphens)
}

/// The query as a matcher: fast ASCII-CI literal engine or compiled regex over
/// normalized text, optional case folding, and whole-word boundaries except for
/// literal queries in unsegmented scripts. A literal query folds the page's marks
/// in the scripts it writes none in; a regex query matches as written.
struct Matcher {
    kind: MatchKind,
    capture_bounded: bool,
    literal_bounded: bool,
    /// The capture groups of the hyphens that only a broken line may leave out.
    hyphens: std::ops::Range<usize>,
    mark_folds: MarkScripts,
    bloom: Option<QueryBloom>,
}

impl Matcher {
    fn new(
        query: &str,
        match_case: bool,
        whole_word: bool,
        use_regex: bool,
    ) -> Result<Self, NativeError> {
        // The index holds composed text. Ligatures stay as typed in a pattern, where they are syntax.
        let query = if use_regex {
            query.nfc().collect()
        } else {
            normalize_search_fragment(query)
        };
        let mark_folds = if use_regex {
            MarkScripts::NONE
        } else {
            search_mark_folds(&query)
        };
        let bounded = whole_word && (use_regex || !contains_unsegmented_script(&query));
        let fast_literal_bounds = !use_regex
            && !query.starts_with(char::is_whitespace)
            && !query.ends_with(char::is_whitespace)
            && query.chars().next().is_some_and(is_word_character)
            && query.chars().next_back().is_some_and(is_word_character);
        let literal_bounded = bounded && fast_literal_bounds;
        let capture_bounded = bounded && !literal_bounded;

        if !use_regex {
            static WHITESPACE: OnceLock<Regex> = OnceLock::new();
            let tokens: Vec<&str> = WHITESPACE
                .get_or_init(|| Regex::new(r"\s+").expect("whitespace pattern is valid"))
                .split(&query)
                .collect();
            // The page's filter reads a broken line without its hyphen.
            let bloom =
                QueryBloom::from_tokens(tokens.iter().flat_map(|t| t.split('-')), !match_case);
            let words: Vec<(String, usize)> = tokens.iter().map(|t| word_pattern(t)).collect();
            let hyphens = words.iter().map(|(_, hyphens)| hyphens).sum::<usize>();

            if hyphens == 0 && !capture_bounded && tokens.len() == 1 && !tokens[0].is_empty() {
                let token = tokens[0];
                if !match_case && token.is_ascii() {
                    let has_i = token.bytes().any(|b| b.eq_ignore_ascii_case(&b'i'));
                    if token.len() >= 3 {
                        let needle_lo: Vec<u8> = token
                            .as_bytes()
                            .iter()
                            .map(u8::to_ascii_lowercase)
                            .collect();
                        let fallback_pattern = has_i.then(|| regex::escape(token));
                        return Ok(Self {
                            kind: MatchKind::AsciiCi {
                                needle_lo,
                                fallback_pattern,
                                fallback_regex: OnceLock::new(),
                            },
                            capture_bounded: false,
                            literal_bounded,
                            hyphens: 0..0,
                            mark_folds,
                            bloom,
                        });
                    }
                    let escaped = regex::escape(token);
                    let ascii_regex = RegexBuilder::new(&escaped)
                        .unicode(false)
                        .case_insensitive(true)
                        .build()
                        .map_err(|error| {
                            invalid_request(format!("Invalid search regex: {error}"))
                        })?;
                    let fallback_pattern = has_i.then_some(escaped);
                    return Ok(Self {
                        kind: MatchKind::ShortAsciiCi {
                            ascii_regex,
                            fallback_pattern,
                            fallback_regex: OnceLock::new(),
                        },
                        capture_bounded: false,
                        literal_bounded,
                        hyphens: 0..0,
                        mark_folds,
                        bloom,
                    });
                }
                let escaped = regex::escape(token);
                let regex = RegexBuilder::new(&escaped)
                    .unicode(!match_case)
                    .case_insensitive(!match_case)
                    .build()
                    .map_err(|error| invalid_request(format!("Invalid search regex: {error}")))?;
                return Ok(Self {
                    kind: MatchKind::Regex(regex),
                    capture_bounded: false,
                    literal_bounded,
                    hyphens: 0..0,
                    mark_folds,
                    bloom,
                });
            }

            let pattern = words
                .into_iter()
                .map(|(pattern, _)| pattern)
                .collect::<Vec<_>>()
                .join(r"\s+");
            let first_hyphen = 1 + usize::from(capture_bounded);
            let pattern = if capture_bounded {
                format!(
                    r"(?:\A|[^{WORD_CHARACTER_CLASS}])({pattern})(?:[^{WORD_CHARACTER_CLASS}]|\z)"
                )
            } else {
                pattern
            };
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(!match_case)
                .build()
                .map_err(|error| invalid_request(format!("Invalid search regex: {error}")))?;
            return Ok(Self {
                kind: MatchKind::Regex(regex),
                capture_bounded,
                literal_bounded,
                hyphens: first_hyphen..first_hyphen + hyphens,
                mark_folds,
                bloom,
            });
        }

        let bloom = QueryBloom::from_regex(&query, !match_case);
        let pattern = if capture_bounded {
            format!(r"(?:\A|[^{WORD_CHARACTER_CLASS}])({query})(?:[^{WORD_CHARACTER_CLASS}]|\z)")
        } else {
            query
        };
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!match_case)
            .build()
            .map_err(|error| invalid_request(format!("Invalid search regex: {error}")))?;
        Ok(Self {
            kind: MatchKind::Regex(regex),
            capture_bounded,
            literal_bounded,
            hyphens: 0..0,
            mark_folds,
            bloom,
        })
    }

    /// Non-empty match byte ranges in `text`. Each search resumes at the end
    /// of the previous match, so one boundary character can close a whole
    /// word and open the next. `normalized` is the form of the page `text` is, if
    /// it is not the page's own.
    fn matches<'a>(
        &'a self,
        text: &'a str,
        normalized: Option<&'a NormalizedText>,
    ) -> impl Iterator<Item = (usize, usize)> + 'a {
        let mut position = 0usize;
        let is_ascii_text = text.is_ascii();
        let active_regex = match &self.kind {
            MatchKind::Regex(regex) => Some(regex),
            MatchKind::ShortAsciiCi {
                fallback_pattern: Some(pattern),
                fallback_regex,
                ..
            } if !is_ascii_text => Some(fallback_regex.get_or_init(|| {
                RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .build()
                    .expect("escaped ASCII literal regex is valid")
            })),
            MatchKind::ShortAsciiCi { ascii_regex, .. } => Some(ascii_regex),
            MatchKind::AsciiCi {
                fallback_pattern: Some(pattern),
                fallback_regex,
                ..
            } if !is_ascii_text => Some(fallback_regex.get_or_init(|| {
                RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .build()
                    .expect("escaped ASCII literal regex is valid")
            })),
            MatchKind::AsciiCi { .. } => None,
        };
        let mut locations = (self.capture_bounded || !self.hyphens.is_empty()).then(|| {
            active_regex
                .expect("capture groups imply regex")
                .capture_locations()
        });
        let bytes = text.as_bytes();
        std::iter::from_fn(move || {
            while position <= text.len() {
                let (start, end) = if let Some(regex) = active_regex {
                    if let Some(locations) = locations.as_mut() {
                        regex.captures_read_at(locations, text, position)?;
                        let (start, end) = locations.get(usize::from(self.capture_bounded))?;
                        let unwritten = |group| {
                            locations
                                .get(group)
                                .filter(|(from, to)| from == to)
                                .map(|(from, _)| from)
                        };
                        if self.hyphens.clone().filter_map(unwritten).any(|offset| {
                            !normalized.is_some_and(|text| text.line_broken_at(offset))
                        }) {
                            position =
                                start + text[start..].chars().next().map_or(1, char::len_utf8);
                            continue;
                        }
                        (start, end)
                    } else {
                        let found = regex.find_at(text, position)?;
                        (found.start(), found.end())
                    }
                } else {
                    let MatchKind::AsciiCi { needle_lo, .. } = &self.kind else {
                        unreachable!()
                    };
                    let rel = find_bytes_ascii_ci(&bytes[position..], needle_lo)?;
                    let s = position + rel;
                    (s, s + needle_lo.len())
                };
                if start == end {
                    position = start + text[start..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                if self.literal_bounded {
                    let prev_word = text[..start]
                        .chars()
                        .next_back()
                        .is_some_and(is_word_character);
                    let next_word = text[end..].chars().next().is_some_and(is_word_character);
                    if prev_word || next_word {
                        position = start + text[start..].chars().next().map_or(1, char::len_utf8);
                        continue;
                    }
                }
                position = end;
                return Some((start, end));
            }
            None
        })
    }
}

fn is_js_whitespace(character: char) -> bool {
    character == '\u{feff}' || (character != '\u{85}' && character.is_whitespace())
}

fn collapse_whitespace(value: &str) -> String {
    let mut collapsed = String::with_capacity(value.len());
    let mut in_whitespace = false;
    for character in value.chars() {
        if is_js_whitespace(character) {
            if !in_whitespace {
                collapsed.push(' ');
                in_whitespace = true;
            }
            continue;
        }
        collapsed.push(character);
        in_whitespace = false;
    }
    collapsed
}

fn build_excerpt(
    text: &str,
    (start_byte, end_byte): (usize, usize),
    context_chars: usize,
) -> SearchExcerpt {
    // Context boundaries round down in UTF-16, including a scalar whose
    // trailing surrogate precedes the match and excluding one after it.
    let excerpt_start_byte = text[..start_byte]
        .char_indices()
        .rev()
        .scan(0, |units, (byte, character)| {
            if *units >= context_chars {
                return None;
            }
            *units += character.len_utf16();
            Some(byte)
        })
        .last()
        .unwrap_or(start_byte);
    let mut excerpt_end_byte = end_byte;
    let mut after_units = 0usize;
    let mut suffix = false;
    for character in text[end_byte..].chars() {
        after_units += character.len_utf16();
        if after_units <= context_chars {
            excerpt_end_byte += character.len_utf8();
        } else {
            suffix = true;
            break;
        }
    }
    let before = collapse_whitespace(
        text[excerpt_start_byte..start_byte].trim_start_matches(is_js_whitespace),
    );
    let mut after = collapse_whitespace(&text[end_byte..excerpt_end_byte]);
    if after.ends_with(' ') {
        after.pop();
    }
    SearchExcerpt {
        // The rounded start, which reaches the text start when it keeps a
        // leading surrogate pair whole.
        prefix: excerpt_start_byte > 0,
        suffix,
        before,
        matched_text: text[start_byte..end_byte].to_string(),
        after,
    }
}

fn search_with_visitor(
    page_count: u32,
    coverage: Coverage,
    selected: &[usize],
    options: &SearchOptions,
    mut page_folds: Option<&mut PageFolds>,
    mut page_blooms: Option<&mut PageBlooms>,
    mut visit_pages: impl FnMut(
        &[usize],
        &mut dyn FnMut(usize, u32, &str) -> Result<bool, NativeError>,
    ) -> Result<(), NativeError>,
) -> Result<SearchResponse, NativeError> {
    let matcher = Matcher::new(
        &options.query,
        options.match_case,
        options.whole_word,
        options.use_regex,
    )?;
    let mut results = VecDeque::new();
    let mut truncated = false;
    let mut match_count = 0;
    let mut scratch = String::new();
    visit_pages(selected, &mut |record_index, _, text| {
        // Fast bloom-filter precheck on cached pages before touching normalization or regex.
        if let (Some(query_bloom), Some(blooms)) = (matcher.bloom.as_ref(), page_blooms.as_deref())
        {
            if let Some(page_bloom) = blooms.blooms[record_index].as_deref() {
                if !query_bloom.matches(page_bloom) {
                    return Ok(true);
                }
            }
        }
        let mut uncached = None;
        let normalized = match (page_folds.as_deref_mut(), page_blooms.as_deref_mut()) {
            (Some(folds), Some(blooms)) => {
                if matcher.mark_folds == MarkScripts::ALL {
                    let norm = folds.fold(record_index, text, &mut scratch, &mut uncached);
                    let need_bloom = blooms.blooms[record_index].is_none();
                    if need_bloom {
                        // Drop `norm` borrow of `folds` to check post-fold budget before allocating.
                        let _ = norm;
                        if folds.remaining_bytes >= BLOOM_HEAP_BYTES {
                            let folded_text = uncached
                                .as_ref()
                                .or_else(|| {
                                    folds.pages[record_index].as_ref().and_then(Option::as_ref)
                                })
                                .map_or(text, |value| value.text.as_str());
                            if blooms.ensure_bloom(record_index, folded_text, true) {
                                folds.remaining_bytes -= BLOOM_HEAP_BYTES;
                            }
                        }
                        if uncached.is_some() {
                            uncached.as_ref()
                        } else {
                            folds.pages[record_index].as_ref().and_then(Option::as_ref)
                        }
                    } else {
                        norm
                    }
                } else {
                    let meta = blooms.ensure_meta(record_index, text);
                    // Build bloom lazily when we have to inspect this page anyway.
                    if blooms.blooms[record_index].is_none()
                        && folds.remaining_bytes >= BLOOM_HEAP_BYTES
                    {
                        let mut tmp_all = None;
                        let _ = folds.fold(record_index, text, &mut scratch, &mut tmp_all);
                        if folds.remaining_bytes >= BLOOM_HEAP_BYTES {
                            let all_text = tmp_all
                                .as_ref()
                                .or_else(|| {
                                    folds.pages[record_index].as_ref().and_then(Option::as_ref)
                                })
                                .map_or(text, |value| value.text.as_str());
                            if blooms.ensure_bloom(record_index, all_text, true) {
                                folds.remaining_bytes -= BLOOM_HEAP_BYTES;
                            }
                        }
                        if let (Some(query_bloom), Some(page_bloom)) = (
                            matcher.bloom.as_ref(),
                            blooms.blooms[record_index].as_deref(),
                        ) {
                            if !query_bloom.matches(page_bloom) {
                                return Ok(true);
                            }
                        }
                    }
                    if matcher.mark_folds == MarkScripts::NONE {
                        blooms.base_fold(
                            record_index,
                            text,
                            &mut scratch,
                            &mut folds.remaining_bytes,
                            &mut uncached,
                        )
                    } else if (meta & !matcher.mark_folds.0 & MarkScripts::ALL.0) == 0 {
                        // Page has no marks in the scripts preserved by this query:
                        // its `MarkScripts::ALL` fold is identical.
                        folds.fold(record_index, text, &mut scratch, &mut uncached)
                    } else {
                        uncached = needs_normalization(text, matcher.mark_folds)
                            .then(|| NormalizedText::new(text, matcher.mark_folds, &mut scratch));
                        uncached.as_ref()
                    }
                }
            }
            (Some(folds), None) if matcher.mark_folds == MarkScripts::ALL => {
                folds.fold(record_index, text, &mut scratch, &mut uncached)
            }
            _ => {
                uncached = needs_normalization(text, matcher.mark_folds)
                    .then(|| NormalizedText::new(text, matcher.mark_folds, &mut scratch));
                uncached.as_ref()
            }
        };
        let haystack = normalized.map_or(text, |value| value.text.as_str());
        let defer_offset_map = options.result_offset.is_none();
        let mut ascii = None;
        let (mut mapped_byte, mut mapped_utf16) = (0, 0);
        for (page_match_index, (start, end)) in matcher.matches(haystack, normalized).enumerate() {
            let match_index = match_count;
            match_count += 1;
            if options
                .result_offset
                .is_some_and(|offset| match_index < offset)
            {
                continue;
            }
            if options.result_offset.is_some() && results.len() >= options.limit {
                truncated = true;
                return Ok(false);
            }
            if defer_offset_map {
                // Defer original_byte_range + UTF-16 counting to pass 2 for the kept window only.
                results.push_back((
                    record_index,
                    page_match_index,
                    match_index,
                    (0, 0),
                    (start, end),
                ));
                if results.len() > options.limit {
                    results.pop_front();
                }
                continue;
            }
            let bytes = match normalized {
                Some(value) => value.original_byte_range(start, end),
                None => (start, end),
            };
            let utf16 = if *ascii.get_or_insert_with(|| text.is_ascii()) {
                bytes
            } else {
                // Matches advance in source order, including repeated ranges
                // inside an expanded ligature. Count each preceding scalar once.
                mapped_utf16 += utf16_len(&text[mapped_byte..bytes.0]);
                mapped_byte = bytes.0;
                (
                    mapped_utf16,
                    mapped_utf16 + utf16_len(&text[bytes.0..bytes.1]),
                )
            };
            results.push_back((record_index, page_match_index, match_index, utf16, bytes));
            if results.len() > options.limit {
                results.pop_front();
            }
        }
        Ok(true)
    })?;
    let mut kept_pages: Vec<usize> = results.iter().map(|result| result.0).collect();
    kept_pages.dedup();
    let mut kept = Vec::with_capacity(results.len());
    let mut results = results.into_iter().peekable();
    let defer_offset_map = options.result_offset.is_none();
    visit_pages(&kept_pages, &mut |record_index, page_number, text| {
        if defer_offset_map {
            let mut uncached = None;
            let normalized = match (page_folds.as_deref_mut(), page_blooms.as_deref_mut()) {
                (Some(folds), Some(blooms)) => {
                    if matcher.mark_folds == MarkScripts::ALL {
                        folds.fold(record_index, text, &mut scratch, &mut uncached)
                    } else if matcher.mark_folds == MarkScripts::NONE {
                        blooms.base_fold(
                            record_index,
                            text,
                            &mut scratch,
                            &mut folds.remaining_bytes,
                            &mut uncached,
                        )
                    } else if (blooms.ensure_meta(record_index, text)
                        & !matcher.mark_folds.0
                        & MarkScripts::ALL.0)
                        == 0
                    {
                        folds.fold(record_index, text, &mut scratch, &mut uncached)
                    } else {
                        uncached = needs_normalization(text, matcher.mark_folds)
                            .then(|| NormalizedText::new(text, matcher.mark_folds, &mut scratch));
                        uncached.as_ref()
                    }
                }
                (Some(folds), None) if matcher.mark_folds == MarkScripts::ALL => {
                    folds.fold(record_index, text, &mut scratch, &mut uncached)
                }
                _ => {
                    uncached = needs_normalization(text, matcher.mark_folds)
                        .then(|| NormalizedText::new(text, matcher.mark_folds, &mut scratch));
                    uncached.as_ref()
                }
            };
            let is_ascii = text.is_ascii();
            let (mut mapped_byte, mut mapped_utf16) = (0, 0);
            while let Some((_, page_match_index, match_index, _, (norm_start, norm_end))) =
                results.next_if(|result| result.0 == record_index)
            {
                let bytes = match normalized {
                    Some(value) => value.original_byte_range(norm_start, norm_end),
                    None => (norm_start, norm_end),
                };
                let utf16 = if is_ascii {
                    bytes
                } else {
                    mapped_utf16 += utf16_len(&text[mapped_byte..bytes.0]);
                    mapped_byte = bytes.0;
                    (
                        mapped_utf16,
                        mapped_utf16 + utf16_len(&text[bytes.0..bytes.1]),
                    )
                };
                kept.push(SearchMatch {
                    page_number,
                    page_match_index,
                    match_index,
                    start_offset: utf16.0,
                    end_offset: utf16.1,
                    excerpt: build_excerpt(text, bytes, options.context_chars),
                });
            }
            return Ok(true);
        }
        while let Some((_, page_match_index, match_index, utf16, bytes)) =
            results.next_if(|result| result.0 == record_index)
        {
            kept.push(SearchMatch {
                page_number,
                page_match_index,
                match_index,
                start_offset: utf16.0,
                end_offset: utf16.1,
                excerpt: build_excerpt(text, bytes, options.context_chars),
            });
        }
        Ok(true)
    })?;
    Ok(SearchResponse {
        results: kept,
        truncated,
        page_count,
        coverage,
    })
}

pub fn search_index<R: Read + Seek>(
    index: &mut SearchIndex<R>,
    options: &SearchOptions,
) -> Result<SearchResponse, NativeError> {
    let selected: Vec<usize> = (0..index.records.len())
        .filter(|&record_index| {
            options
                .pages
                .as_ref()
                .is_none_or(|pages| pages.contains(&index.records[record_index].page_number))
        })
        .collect();
    let page_count = index.meta.page_count;
    let coverage = index.coverage();
    search_with_visitor(
        page_count,
        coverage,
        &selected,
        options,
        None,
        None,
        |indices, visit| index.visit_pages(indices, visit),
    )
}

/// Zero-copy search over an in-memory index, avoiding the 4 MiB chunk buffer
/// used for generic readers, with the page folds of the resident index.
fn search_index_borrowed(
    index: &SearchIndex<Cursor<&[u8]>>,
    options: &SearchOptions,
    page_folds: Option<&mut PageFolds>,
) -> Result<SearchResponse, NativeError> {
    let selected: Vec<usize> = (0..index.records.len())
        .filter(|&record_index| {
            options
                .pages
                .as_ref()
                .is_none_or(|pages| pages.contains(&index.records[record_index].page_number))
        })
        .collect();
    let page_count = index.meta.page_count;
    let coverage = index.coverage();
    search_with_visitor(
        page_count,
        coverage,
        &selected,
        options,
        page_folds,
        None,
        |indices, visit| index.visit_pages_borrowed(indices, visit),
    )
}

/// Matches a single page's UTF-8 text into a bounded UTF-16 range window.
pub fn match_page_window(
    text: &str,
    query: &str,
    match_case: bool,
    whole_word: bool,
    use_regex: bool,
    max_matches: usize,
    result_offset: Option<usize>,
) -> Result<MatchPageResponse, NativeError> {
    if query.is_empty() {
        return Err(invalid_request("Missing required query"));
    }
    if query.encode_utf16().count() > MAX_QUERY_UTF16_UNITS {
        return Err(too_large(format!(
            "Search query exceeds the {MAX_QUERY_UTF16_UNITS}-character admission ceiling"
        )));
    }
    if max_matches == 0 || max_matches > MAX_MATCH_PAGE_LIMIT {
        return Err(too_large("Search maxMatches exceeds its admission ceiling"));
    }
    if text.len() > MAX_PAGE_TEXT_BYTES {
        return Err(too_large(format!(
            "Page text exceeds the {MAX_PAGE_TEXT_BYTES}-byte admission ceiling"
        )));
    }
    let matcher = Matcher::new(query, match_case, whole_word, use_regex)?;
    let normalized = needs_normalization(text, matcher.mark_folds)
        .then(|| NormalizedText::new(text, matcher.mark_folds, &mut String::new()));
    let haystack = normalized
        .as_ref()
        .map_or(text, |value| value.text.as_str());
    let mut ascii = None;
    let (mut mapped_byte, mut mapped_utf16) = (0, 0);
    let mut matches = VecDeque::new();
    let mut match_count = 0usize;
    let mut truncated = false;

    for (start, end) in matcher.matches(haystack, normalized.as_ref()) {
        let page_match_index = match_count;
        match_count += 1;
        if result_offset.is_some_and(|offset| page_match_index < offset) {
            continue;
        }
        if result_offset.is_some() && matches.len() >= max_matches {
            truncated = true;
            break;
        }
        let bytes = match &normalized {
            Some(value) => value.original_byte_range(start, end),
            None => (start, end),
        };
        let utf16 = if *ascii.get_or_insert_with(|| text.is_ascii()) {
            bytes
        } else {
            mapped_utf16 += utf16_len(&text[mapped_byte..bytes.0]);
            mapped_byte = bytes.0;
            (
                mapped_utf16,
                mapped_utf16 + utf16_len(&text[bytes.0..bytes.1]),
            )
        };
        matches.push_back(PageWindowMatch {
            page_match_index,
            start_offset: utf16.0,
            end_offset: utf16.1,
        });
        if matches.len() > max_matches {
            matches.pop_front();
        }
    }

    Ok(MatchPageResponse {
        matches: matches.into_iter().collect(),
        truncated,
        match_count,
    })
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireResultOffset {
    Number(usize),
    Tag(String),
}

impl WireResultOffset {
    fn into_option(self) -> Result<Option<usize>, NativeError> {
        match self {
            Self::Number(value) => Ok(Some(value)),
            Self::Tag(tag) if tag == "last" => Ok(None),
            Self::Tag(tag) => Err(invalid_request(format!("Invalid resultOffset: {tag}"))),
        }
    }
}

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireSearchQuery {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    context_chars: Option<usize>,
    #[serde(default)]
    result_offset: Option<WireResultOffset>,
    #[serde(default)]
    match_case: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    use_regex: bool,
    #[serde(default)]
    pages: Option<Vec<u32>>,
}

impl WireSearchQuery {
    fn into_options(self) -> Result<SearchOptions, NativeError> {
        if self.query.is_empty() {
            return Err(invalid_request("Missing required query"));
        }
        if self.query.encode_utf16().count() > MAX_QUERY_UTF16_UNITS {
            return Err(too_large(format!(
                "Search query exceeds the {MAX_QUERY_UTF16_UNITS}-character admission ceiling"
            )));
        }
        let limit = self.limit.unwrap_or(MAX_RESULT_LIMIT);
        let context_chars = self.context_chars.unwrap_or(24);
        if limit > MAX_RESULT_LIMIT || context_chars > MAX_CONTEXT_CHARS {
            return Err(too_large(
                "Search limit, context or result offset exceeds its admission ceiling",
            ));
        }
        let result_offset = match self.result_offset {
            None => Some(0),
            Some(offset) => offset.into_option()?,
        };
        let pages = match self.pages {
            None => None,
            Some(list) if list.is_empty() => None,
            Some(list) => {
                let mut set = BTreeSet::new();
                for page in list {
                    if page == 0 {
                        return Err(invalid_request("Invalid page number in pages: 0"));
                    }
                    set.insert(page);
                }
                Some(set)
            }
        };
        Ok(SearchOptions {
            query: self.query,
            limit,
            context_chars,
            result_offset,
            match_case: self.match_case,
            whole_word: self.whole_word,
            use_regex: self.use_regex,
            pages,
        })
    }
}

/// Byte budget of the resident index: its copied bytes, page slots and the
/// page folds kept for it. A larger index is searched without one.
const RESIDENT_INDEX_MAX_BYTES: usize = 48 * 1024 * 1024;

/// The index the last search read, with the page folds it computed, so the
/// next query of the same document skips folding: typing a query searches
/// once per keystroke, and folding vocalized pages costs more than matching.
///
/// Each viewer WASM instance or warm desktop engine owns one. A search reuses it only when the request
/// carries the same index bytes, which embed the document revision, so a
/// rebuilt or replaced index is never answered from it; any other index
/// replaces it. The owning process or worker frees it on shutdown.
struct ResidentIndex {
    revision: String,
    prefix: Vec<u8>,
    text: String,
    meta: ScanMetadata,
    records: Vec<PageRecord>,
    coverage: Coverage,
    folds: PageFolds,
    blooms: Option<PageBlooms>,
}

impl ResidentIndex {
    fn new(
        bytes: &[u8],
        revision: &str,
        index: &SearchIndex<Cursor<&[u8]>>,
        max_bytes: usize,
    ) -> Option<Self> {
        let record_count = index.records.len();
        let slots =
            record_count.checked_mul(std::mem::size_of::<Option<Option<NormalizedText>>>())?;
        let remaining_bytes = max_bytes.checked_sub(bytes.len().checked_add(slots)?)?;
        let text_start = index
            .records
            .first()
            .map_or(bytes.len(), |record| record.offset);
        let text = std::str::from_utf8(&bytes[text_start..]).ok()?;
        let mut rel_records = Vec::with_capacity(record_count);
        for record in &index.records {
            let rel_start = record.offset.checked_sub(text_start)?;
            let rel_end = rel_start.checked_add(record.byte_len)?;
            if !text.is_char_boundary(rel_start) || !text.is_char_boundary(rel_end) {
                return None;
            }
            rel_records.push(PageRecord {
                page_number: record.page_number,
                offset: rel_start,
                byte_len: record.byte_len,
            });
        }
        let mut pages = Vec::new();
        pages.resize_with(record_count, || None);
        // Enable page trigram blooms + base-fold caches when operating under a real
        // multi-megabyte budget and their metadata slots fit within `remaining_bytes`,
        // keeping small unit-test budgets exact on `folds.remaining_bytes`.
        let bloom_slot_bytes = record_count.saturating_mul(
            std::mem::size_of::<u8>()
                + std::mem::size_of::<Option<Box<[u64; BLOOM_WORDS]>>>()
                + std::mem::size_of::<Option<Option<NormalizedText>>>(),
        );
        let (blooms, remaining_bytes) =
            if max_bytes >= 1024 * 1024 && remaining_bytes >= bloom_slot_bytes {
                (
                    Some(PageBlooms::new(record_count)),
                    remaining_bytes - bloom_slot_bytes,
                )
            } else {
                (None, remaining_bytes)
            };
        Some(Self {
            revision: revision.to_string(),
            prefix: bytes[..text_start].to_vec(),
            text: text.to_string(),
            meta: index.meta,
            records: rel_records,
            coverage: index.coverage(),
            folds: PageFolds {
                pages,
                remaining_bytes,
            },
            blooms,
        })
    }

    fn matches_bytes(&self, bytes: &[u8]) -> bool {
        bytes.len() == self.prefix.len() + self.text.len()
            && &bytes[..self.prefix.len()] == self.prefix.as_slice()
            && &bytes[self.prefix.len()..] == self.text.as_bytes()
    }
}

thread_local! {
    static RESIDENT_INDEX: std::cell::RefCell<Option<ResidentIndex>> =
        const { std::cell::RefCell::new(None) };
}

fn search_resident_cached(
    current: &mut ResidentIndex,
    options: &SearchOptions,
) -> Result<SearchResponse, NativeError> {
    let selected: Vec<usize> = (0..current.records.len())
        .filter(|&record_index| {
            options
                .pages
                .as_ref()
                .is_none_or(|pages| pages.contains(&current.records[record_index].page_number))
        })
        .collect();
    let page_count = current.meta.page_count;
    let coverage = current.coverage.clone();
    let records = &current.records;
    let text_all = current.text.as_str();
    search_with_visitor(
        page_count,
        coverage,
        &selected,
        options,
        Some(&mut current.folds),
        current.blooms.as_mut(),
        |indices, visit| {
            for &index in indices {
                let record = records[index];
                let page_text = &text_all[record.offset..record.offset + record.byte_len];
                if !visit(index, record.page_number, page_text)? {
                    return Ok(());
                }
            }
            Ok(())
        },
    )
}

/// Searches the index `bytes` with the page folds of `resident`, which is
/// replaced unless it holds these bytes. `None` answers a stale index.
fn search_resident(
    resident: &mut Option<ResidentIndex>,
    bytes: &[u8],
    document_revision: &str,
    options: &SearchOptions,
    max_bytes: usize,
) -> Result<Option<SearchResponse>, NativeError> {
    if let Some(current) = resident.as_mut() {
        if current.matches_bytes(bytes) {
            if current.revision != document_revision {
                return Ok(None);
            }
            return search_resident_cached(current, options).map(Some);
        }
    }
    let Some(index) = load_index_bytes(bytes, document_revision)? else {
        return Ok(None);
    };
    // Free the old copy before taking the new one.
    *resident = None;
    *resident = ResidentIndex::new(bytes, document_revision, &index, max_bytes);
    if let Some(current) = resident.as_mut() {
        search_resident_cached(current, options).map(Some)
    } else {
        search_index_borrowed(&index, options, None).map(Some)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum WasmRequestHeader {
    #[serde(rename_all = "camelCase")]
    Index {
        document_revision: String,
        #[serde(default)]
        page_count: Option<u32>,
        #[serde(default)]
        max_page_text_bytes: Option<usize>,
        #[serde(default)]
        max_total_text_bytes: Option<usize>,
    },
    #[serde(rename_all = "camelCase")]
    Stat { document_revision: String },
    #[serde(rename_all = "camelCase")]
    Search {
        document_revision: String,
        #[serde(flatten)]
        search: WireSearchQuery,
    },
    #[serde(rename_all = "camelCase")]
    SearchPages {
        document_revision: String,
        #[serde(default)]
        page_count: Option<u32>,
        #[serde(default)]
        max_page_text_bytes: Option<usize>,
        #[serde(default)]
        max_total_text_bytes: Option<usize>,
        #[serde(default = "default_true")]
        allow_regex: bool,
        #[serde(flatten)]
        search: WireSearchQuery,
    },
    #[serde(rename_all = "camelCase")]
    MatchPage {
        query: String,
        #[serde(default)]
        match_case: bool,
        #[serde(default)]
        whole_word: bool,
        #[serde(default)]
        use_regex: bool,
        max_matches: usize,
        #[serde(default)]
        result_offset: Option<WireResultOffset>,
    },
}

fn default_true() -> bool {
    true
}

fn encode_json(value: &impl Serialize) -> Result<Vec<u8>, NativeError> {
    serde_json::to_vec(value)
        .map_err(|error| NativeError::new(NativeErrorCode::NativeFailure, error.to_string()))
}

/// Dispatches one binary-framed WASM request (`EPSR` + version + header_len + JSON + payload).
pub fn handle_wasm_request(request: &[u8]) -> Result<Vec<u8>, NativeError> {
    if request.len() < REQUEST_PREFIX_SIZE {
        return Err(invalid_request("Truncated pdf-search WASM request"));
    }
    if &request[0..4] != REQUEST_MAGIC {
        return Err(invalid_request("Invalid pdf-search WASM request magic"));
    }
    let version = u32::from_le_bytes(request[4..8].try_into().unwrap());
    if version != REQUEST_VERSION {
        return Err(invalid_request(format!(
            "Unsupported pdf-search WASM request version: {version}"
        )));
    }
    let header_len = u32::from_le_bytes(request[8..12].try_into().unwrap()) as usize;
    let header_end = REQUEST_PREFIX_SIZE
        .checked_add(header_len)
        .filter(|&end| end <= request.len())
        .ok_or_else(|| invalid_request("Truncated pdf-search WASM request header"))?;
    let header: WasmRequestHeader =
        serde_json::from_slice(&request[REQUEST_PREFIX_SIZE..header_end]).map_err(|error| {
            invalid_request(format!("Invalid pdf-search WASM request header: {error}"))
        })?;
    let payload = &request[header_end..];

    match header {
        WasmRequestHeader::Index {
            document_revision,
            page_count,
            max_page_text_bytes,
            max_total_text_bytes,
        } => {
            let budget = TextBudget::validated(max_page_text_bytes, max_total_text_bytes)?;
            let parsed = parse_binary_pages(payload, page_count, &document_revision, budget)?;
            let coverage_json = encode_json(&parsed.coverage())?;
            let (revision_len, record_count, index_len) = validate_serialized_index_layout(
                &document_revision,
                parsed.pages.len(),
                parsed.total_text_bytes,
            )?;
            let coverage_len = u32::try_from(coverage_json.len())
                .map_err(|_| too_large("Search coverage JSON exceeds u32 length"))?;
            let total_output_len = 4usize
                .checked_add(coverage_json.len())
                .and_then(|len| len.checked_add(index_len))
                .ok_or_else(|| too_large("Search index output size overflow"))?;
            let mut output = Vec::with_capacity(total_output_len);
            output.extend_from_slice(&coverage_len.to_le_bytes());
            output.extend_from_slice(&coverage_json);
            write_index_header_and_records(
                &mut output,
                parsed.meta,
                &document_revision,
                revision_len,
                record_count,
                parsed
                    .pages
                    .iter()
                    .map(|&(page_number, text)| (page_number, text.len())),
            )?;
            for &(_, text) in &parsed.pages {
                output.extend_from_slice(text.as_bytes());
            }
            Ok(output)
        }
        WasmRequestHeader::Stat { document_revision } => {
            if document_revision.is_empty() || document_revision.len() > MAX_DOCUMENT_REVISION_BYTES
            {
                return Err(invalid_request(
                    "Search index document revision has an invalid length",
                ));
            }
            match load_index_bytes(payload, &document_revision)? {
                None => encode_json(&serde_json::json!({ "stale": true })),
                Some(index) => encode_json(&index.coverage()),
            }
        }
        WasmRequestHeader::Search {
            document_revision,
            search,
        } => {
            if document_revision.is_empty() || document_revision.len() > MAX_DOCUMENT_REVISION_BYTES
            {
                return Err(invalid_request(
                    "Search index document revision has an invalid length",
                ));
            }
            let options = search.into_options()?;
            let response = RESIDENT_INDEX.with_borrow_mut(|resident| {
                search_resident(
                    resident,
                    payload,
                    &document_revision,
                    &options,
                    RESIDENT_INDEX_MAX_BYTES,
                )
            })?;
            match response {
                None => encode_json(&serde_json::json!({ "stale": true })),
                Some(response) => encode_json(&response),
            }
        }
        WasmRequestHeader::SearchPages {
            document_revision,
            page_count,
            max_page_text_bytes,
            max_total_text_bytes,
            allow_regex,
            search,
        } => {
            let options = search.into_options()?;
            if !allow_regex && options.use_regex {
                return Err(invalid_request(
                    "Provisional page search does not support regex queries",
                ));
            }
            let budget = TextBudget::validated(max_page_text_bytes, max_total_text_bytes)?;
            let parsed = parse_binary_pages(payload, page_count, &document_revision, budget)?;
            let selected: Vec<usize> = (0..parsed.pages.len())
                .filter(|&record_index| {
                    options
                        .pages
                        .as_ref()
                        .is_none_or(|pages| pages.contains(&parsed.pages[record_index].0))
                })
                .collect();
            let response = search_with_visitor(
                parsed.meta.page_count,
                parsed.coverage(),
                &selected,
                &options,
                None,
                None,
                |indices, visit| {
                    for &index in indices {
                        let (page_number, text) = parsed.pages[index];
                        if !visit(index, page_number, text)? {
                            return Ok(());
                        }
                    }
                    Ok(())
                },
            )?;
            encode_json(&response)
        }
        WasmRequestHeader::MatchPage {
            query,
            match_case,
            whole_word,
            use_regex,
            max_matches,
            result_offset,
        } => {
            let text = std::str::from_utf8(payload)
                .map_err(|_| invalid_request("Match page payload is not valid UTF-8"))?;
            let offset = match result_offset {
                None => Some(0),
                Some(value) => value.into_option()?,
            };
            encode_json(&match_page_window(
                text,
                &query,
                match_case,
                whole_word,
                use_regex,
                max_matches,
                offset,
            )?)
        }
    }
}

#[cfg(test)]
mod tests;
