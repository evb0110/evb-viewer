//! Unified document text search for EVB Viewer (desktop and browser WASM).
//!
//! `evb-pdf-search` builds and searches binary `EVBSIDX4` document text
//! indexes and raw page streams in memory. The index is a derived cache keyed
//! by document revision: a missing, malformed, older-format, or foreign-revision
//! index answers `{"stale":true}` so the caller rebuilds it from the document.

#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
mod wasm;

use evb_native_support::{NativeError, NativeErrorCode};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::OnceLock;
use unicode_normalization::char::{canonical_combining_class, is_combining_mark};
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

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub page_count: u32,
    pub pages_scanned: u32,
    pub pages_written: u32,
    pub truncated: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_text: bool,
    /// The first scanned pages that carry no text, for OCR recommendations.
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
    let mut records = Vec::with_capacity(record_count);
    let mut offset = HEADER_SIZE + revision_len + record_count * RECORD_SIZE;
    let mut previous_page = 0;
    for _ in 0..record_count {
        let mut bytes = [0u8; RECORD_SIZE];
        data.read_exact(&mut bytes)?;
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

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct SearchExcerpt {
    pub prefix: bool,
    pub suffix: bool,
    pub before: String,
    #[serde(rename = "match")]
    pub matched_text: String,
    pub after: String,
}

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
        _ => None,
    }
}

/// Canonical composition plus the presentation ligatures PDF fonts emit and
/// long s; deliberately narrower than NFKC.
fn normalize_search_fragment(value: &str) -> String {
    let mut folded = String::with_capacity(value.len());
    for character in value.chars() {
        match fold_search_ligature(character) {
            Some(replacement) => folded.push_str(replacement),
            None => folded.push(character),
        }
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
/// never fold. Matches `\p{Script=Greek}` intersected with `char::is_alphabetic`
/// without invoking the regex engine per scalar.
#[inline]
fn is_greek_letter(character: char) -> bool {
    matches!(
        character,
        '\u{0370}'..='\u{0373}'
            | '\u{0376}'..='\u{03e1}'
            | '\u{03f0}'..='\u{03ff}'
            | '\u{1d26}'..='\u{1d2a}'
            | '\u{1d5d}'..='\u{1d61}'
            | '\u{1d66}'..='\u{1d6a}'
            | '\u{1dbf}'
            | '\u{1f00}'..='\u{1fff}'
            | '\u{2126}'
            | '\u{ab65}'
            | '\u{10140}'..='\u{10174}'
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

/// Drops the combining marks of `folds` scripts attached to a base
/// character, leaving the text composed. Latin and Cyrillic stay as written.
#[cfg(test)]
fn fold_search_marks(value: &str, folds: MarkScripts) -> String {
    let mut base = None;
    let folded: String = value
        .nfd()
        .filter(|&character| {
            if !is_combining_mark(character) {
                base = Some(character);
                return true;
            }
            !(base.is_some()
                && search_mark_script(character, base).is_some_and(|script| folds.contains(script)))
        })
        .collect();
    folded.nfc().collect()
}

/// Whether `character` may be or carry a mark `fold_search_marks` drops.
fn may_fold_search_mark(character: char, folds: MarkScripts) -> bool {
    match character {
        // Arabic letters that decompose to a hamza or madda above or below.
        '\u{622}'..='\u{626}' | '\u{6c0}' | '\u{6c2}' | '\u{6d3}' => {
            folds.contains(MarkScripts::ARABIC)
        }
        _ => match search_mark_script(character, None) {
            Some(script) => folds.contains(script),
            None => {
                folds.contains(MarkScripts::GREEK)
                    && !is_stable_starter(character)
                    && (is_combining_mark(character)
                        || is_nfd_quick(std::iter::once(character)) != IsNormalized::Yes)
            }
        },
    }
}

/// Reusable scratch buffers for single-pass cluster normalization so vocalized
/// text normalizes without per-cluster heap allocations.
#[derive(Default)]
struct NormalizerScratch {
    folded: String,
    out: String,
}

/// Only changed composition spans need a mapping back to original bytes.
#[derive(Debug)]
struct NormalizedText {
    text: String,
    /// `(norm_start, norm_end, orig_start, orig_end)` — page text is bounded
    /// by `MAX_PAGE_TEXT_BYTES` (32 MiB), so every offset fits in `u32`.
    spans: Vec<(u32, u32, u32, u32)>,
}

/// Whether `character` is an un-decomposable non-Greek base letter whose own
/// NFD/NFC form is invariant and has no search ligature fold.
#[inline]
fn is_nfd_invariant_semitic_letter(character: char) -> bool {
    matches!(
        character,
        '\u{05d0}'..='\u{05ea}'
            | '\u{0620}'..='\u{0621}'
            | '\u{0627}'..='\u{064a}'
            | '\u{0710}'..='\u{072f}'
    )
}

impl NormalizedText {
    fn new(value: &str, folds: MarkScripts) -> Self {
        let mut scratch = NormalizerScratch::default();
        Self::new_with_scratch(value, folds, &mut scratch)
    }

    fn new_with_scratch(value: &str, folds: MarkScripts, scratch: &mut NormalizerScratch) -> Self {
        let mut normalized = Self {
            text: String::with_capacity(value.len()),
            spans: Vec::new(),
        };
        let bytes = value.as_bytes();
        let mut copied = 0;
        while let Some(first) = bytes[copied..].iter().position(|byte| !byte.is_ascii()) {
            let first = copied + first;
            let start = first.saturating_sub(1).max(copied);
            let end = bytes[first..]
                .iter()
                .position(u8::is_ascii)
                .map_or(bytes.len(), |offset| first + offset);
            if is_search_normalized(&value[start..end], folds) {
                normalized.text.push_str(&value[copied..end]);
                copied = end;
                continue;
            }
            normalized.text.push_str(&value[copied..start]);
            let run = &value[start..end];
            let mut iter = run.char_indices().peekable();
            while let Some((rel_start, first_char)) = iter.next() {
                if is_combining_mark(first_char) {
                    while iter.peek().is_some_and(|&(_, c)| is_combining_mark(c)) {
                        iter.next();
                    }
                } else {
                    if ('\u{1100}'..='\u{1112}').contains(&first_char) {
                        if iter
                            .peek()
                            .is_some_and(|&(_, c)| ('\u{1161}'..='\u{1175}').contains(&c))
                        {
                            iter.next();
                            if iter
                                .peek()
                                .is_some_and(|&(_, c)| ('\u{11a8}'..='\u{11c2}').contains(&c))
                            {
                                iter.next();
                            }
                        }
                    } else if ('\u{ac00}'..='\u{d7a3}').contains(&first_char)
                        && iter
                            .peek()
                            .is_some_and(|&(_, c)| ('\u{11a8}'..='\u{11c2}').contains(&c))
                    {
                        iter.next();
                    }
                    while iter.peek().is_some_and(|&(_, c)| is_combining_mark(c)) {
                        iter.next();
                    }
                }
                let rel_end = iter.peek().map_or(run.len(), |&(idx, _)| idx);
                let original = &run[rel_start..rel_end];
                let first_len = first_char.len_utf8();

                // Fast path 1: single character that is already normalized.
                if rel_end - rel_start == first_len {
                    if is_stable_starter(first_char)
                        && (folds == MarkScripts::NONE || !may_fold_search_mark(first_char, folds))
                    {
                        normalized.text.push_str(original);
                        continue;
                    }
                } else if folds != MarkScripts::NONE
                    && is_nfd_invariant_semitic_letter(first_char)
                    && original[first_len..].chars().all(|mark| {
                        search_mark_script(mark, Some(first_char))
                            .is_some_and(|script| folds.contains(script))
                    })
                {
                    // Fast path 2: Hebrew/Arabic/Syriac base letter whose attached marks all fold away.
                    let normalized_start = normalized.text.len();
                    normalized.text.push(first_char);
                    normalized.spans.push((
                        normalized_start as u32,
                        normalized.text.len() as u32,
                        (start + rel_start) as u32,
                        (start + rel_end) as u32,
                    ));
                    continue;
                }

                if is_search_normalized(original, folds) {
                    normalized.text.push_str(original);
                    continue;
                }

                scratch.folded.clear();
                for character in original.chars() {
                    match fold_search_ligature(character) {
                        Some(replacement) => scratch.folded.push_str(replacement),
                        None => scratch.folded.push(character),
                    }
                }

                scratch.out.clear();
                if folds == MarkScripts::NONE {
                    scratch.out.extend(scratch.folded.nfc());
                } else {
                    // By Unicode canonical equivalence, NFD(NFC(x)) == NFD(x), so we can
                    // stream directly from NFD -> mark filter -> NFC without intermediate Strings.
                    let mut base = None;
                    let filtered = scratch.folded.nfd().filter(|&character| {
                        if !is_combining_mark(character) {
                            base = Some(character);
                            return true;
                        }
                        !(base.is_some()
                            && search_mark_script(character, base)
                                .is_some_and(|script| folds.contains(script)))
                    });
                    scratch.out.extend(filtered.nfc());
                }

                let normalized_start = normalized.text.len();
                normalized.text.push_str(&scratch.out);
                if scratch.out.as_str() != original {
                    normalized.spans.push((
                        normalized_start as u32,
                        normalized.text.len() as u32,
                        (start + rel_start) as u32,
                        (start + rel_end) as u32,
                    ));
                }
            }
            copied = end;
        }
        normalized.text.push_str(&value[copied..]);
        normalized
    }

    fn heap_bytes(&self) -> usize {
        self.text.capacity() + self.spans.capacity() * std::mem::size_of::<(u32, u32, u32, u32)>()
    }

    fn original_byte_range(&self, start: usize, end: usize) -> (usize, usize) {
        let original_offset = |offset: usize, end_boundary: bool| {
            let offset_u32 = offset as u32;
            let index = self.spans.partition_point(|&(norm_start, ..)| {
                if end_boundary {
                    norm_start < offset_u32
                } else {
                    norm_start <= offset_u32
                }
            });
            self.spans.get(index.wrapping_sub(1)).map_or(
                offset,
                |&(_, norm_end, orig_start, orig_end)| {
                    let norm_end = norm_end as usize;
                    let orig_start = orig_start as usize;
                    let orig_end = orig_end as usize;
                    if offset >= norm_end {
                        orig_end + (offset - norm_end)
                    } else if end_boundary {
                        orig_end
                    } else {
                        orig_start
                    }
                },
            )
        };
        (original_offset(start, false), original_offset(end, true))
    }
}

/// Scalars that are their own composition, combine with nothing before them
/// and start a new combining sequence: Latin, Cyrillic, Hebrew and Arabic
/// letters, kana, CJK ideographs and Hangul syllables, but not long s.
fn is_stable_starter(character: char) -> bool {
    matches!(
        character,
        '\0'..='\u{17e}'
            | '\u{180}'..='\u{2ff}'
            | '\u{400}'..='\u{482}'
            | '\u{48a}'..='\u{52f}'
            | '\u{5d0}'..='\u{5ea}'
            | '\u{620}'..='\u{64a}'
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

/// The query as a regex: literal or regex query over normalized text, optional
/// case folding, and whole-word boundaries except for literal queries in
/// unsegmented scripts. With boundaries, group 1 is the match and the
/// characters around it only delimit it. A literal query folds the page's
/// marks in the scripts it writes none in; a regex query matches as written.
struct Matcher {
    regex: Regex,
    bounded: bool,
    mark_folds: MarkScripts,
}

impl Matcher {
    fn new(
        query: &str,
        match_case: bool,
        whole_word: bool,
        use_regex: bool,
    ) -> Result<Self, NativeError> {
        let query = normalize_search_fragment(query);
        let mark_folds = if use_regex {
            MarkScripts::NONE
        } else {
            search_mark_folds(&query)
        };
        // Each run of whitespace in a literal query matches any run of
        // whitespace in the page, across a line break or a no-break space.
        let pattern = if use_regex {
            query.clone()
        } else {
            static WHITESPACE: OnceLock<Regex> = OnceLock::new();
            WHITESPACE
                .get_or_init(|| Regex::new(r"\s+").expect("whitespace pattern is valid"))
                .split(&query)
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"\s+")
        };
        let bounded = whole_word && (use_regex || !contains_unsegmented_script(&query));
        let pattern = if bounded {
            format!(r"(?:\A|[^{WORD_CHARACTER_CLASS}])({pattern})(?:[^{WORD_CHARACTER_CLASS}]|\z)")
        } else {
            pattern
        };
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!match_case)
            .build()
            .map_err(|error| invalid_request(format!("Invalid search regex: {error}")))?;
        Ok(Self {
            regex,
            bounded,
            mark_folds,
        })
    }

    /// Non-empty match byte ranges in `text`. Each search resumes at the end
    /// of the previous match, so one boundary character can close a whole
    /// word and open the next.
    fn matches<'a>(&'a self, text: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
        let mut position = 0usize;
        let mut locations = self.bounded.then(|| self.regex.capture_locations());
        std::iter::from_fn(move || {
            while position <= text.len() {
                let (start, end) = if let Some(locations) = locations.as_mut() {
                    self.regex.captures_read_at(locations, text, position)?;
                    locations.get(1)?
                } else {
                    let found = self.regex.find_at(text, position)?;
                    (found.start(), found.end())
                };
                if start == end {
                    position = start + text[start..].chars().next().map_or(1, char::len_utf8);
                    continue;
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
    let excerpt_end_byte = end_byte
        + text[end_byte..]
            .chars()
            .scan(0, |units, character| {
                *units += character.len_utf16();
                (*units <= context_chars).then_some(character.len_utf8())
            })
            .sum::<usize>();
    let before = collapse_whitespace(&text[excerpt_start_byte..start_byte]);
    let after = collapse_whitespace(&text[end_byte..excerpt_end_byte]);
    SearchExcerpt {
        // The rounded start, which reaches the text start when it keeps a
        // leading surrogate pair whole.
        prefix: excerpt_start_byte > 0,
        suffix: text[end_byte..]
            .encode_utf16()
            .take(context_chars + 1)
            .count()
            > context_chars,
        before: before.trim_start_matches(is_js_whitespace).to_string(),
        matched_text: text[start_byte..end_byte].to_string(),
        after: after.trim_end_matches(is_js_whitespace).to_string(),
    }
}

fn search_with_visitor(
    page_count: u32,
    coverage: Coverage,
    selected: &[usize],
    options: &SearchOptions,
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
    let mut scratch = NormalizerScratch::default();
    visit_pages(selected, &mut |record_index, _, text| {
        let normalized = needs_normalization(text, matcher.mark_folds)
            .then(|| NormalizedText::new_with_scratch(text, matcher.mark_folds, &mut scratch));
        let haystack = normalized
            .as_ref()
            .map_or(text, |value| value.text.as_str());
        let mut ascii = None;
        let (mut mapped_byte, mut mapped_utf16) = (0, 0);
        for (page_match_index, (start, end)) in matcher.matches(haystack).enumerate() {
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
            let bytes = match &normalized {
                Some(value) => value.original_byte_range(start, end),
                None => (start, end),
            };
            let utf16 = if *ascii.get_or_insert_with(|| text.is_ascii()) {
                bytes
            } else {
                // Matches advance in source order, including repeated ranges
                // inside an expanded ligature. Count each preceding scalar once.
                mapped_utf16 += text[mapped_byte..bytes.0].encode_utf16().count();
                mapped_byte = bytes.0;
                (
                    mapped_utf16,
                    mapped_utf16 + text[bytes.0..bytes.1].encode_utf16().count(),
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
    visit_pages(&kept_pages, &mut |record_index, page_number, text| {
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
        |indices, visit| index.visit_pages(indices, visit),
    )
}

/// Zero-copy search over an in-memory `SearchIndex<Cursor<T>>` (`Cursor<&[u8]>`
/// or `Cursor<Vec<u8>>`), avoiding the 4 MiB chunk buffer used for generic
/// readers.
pub fn search_index_borrowed<T: AsRef<[u8]>>(
    index: &SearchIndex<Cursor<T>>,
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
        .then(|| NormalizedText::new(text, matcher.mark_folds));
    let haystack = normalized
        .as_ref()
        .map_or(text, |value| value.text.as_str());
    let mut ascii = None;
    let (mut mapped_byte, mut mapped_utf16) = (0, 0);
    let mut matches = VecDeque::new();
    let mut match_count = 0usize;
    let mut truncated = false;

    for (start, end) in matcher.matches(haystack) {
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
            mapped_utf16 += text[mapped_byte..bytes.0].encode_utf16().count();
            mapped_byte = bytes.0;
            (
                mapped_utf16,
                mapped_utf16 + text[bytes.0..bytes.1].encode_utf16().count(),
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

#[derive(Deserialize)]
#[serde(untagged)]
enum WireResultOffset {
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireSearchQuery {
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

/// Bounded resident LRU cache of parsed `EVBSIDX4` indexes and their lazily
/// computed `MarkScripts::ALL` folded page tracks.
const MAX_RESIDENT_CACHE_ENTRIES: usize = 2;
const MAX_RESIDENT_CACHE_BYTES: usize = 48 * 1024 * 1024;

#[derive(Debug)]
enum CachedPageFold {
    Uncomputed,
    Identity,
    Normalized(NormalizedText),
}

#[derive(Debug)]
struct ResidentIndexEntry {
    document_revision: String,
    sample_hash: u64,
    index: SearchIndex<Cursor<Vec<u8>>>,
    folded_all: Vec<CachedPageFold>,
    folded_all_bytes: usize,
}

impl ResidentIndexEntry {
    fn from_parsed(
        document_revision: String,
        payload: &[u8],
        sample_hash: u64,
        parsed: SearchIndex<Cursor<&[u8]>>,
    ) -> Self {
        let record_count = parsed.records.len();
        let mut folded_all = Vec::with_capacity(record_count);
        folded_all.resize_with(record_count, || CachedPageFold::Uncomputed);
        Self {
            document_revision,
            sample_hash,
            index: SearchIndex {
                meta: parsed.meta,
                records: parsed.records,
                data: Cursor::new(payload.to_vec()),
            },
            folded_all,
            folded_all_bytes: 0,
        }
    }

    fn base_bytes(&self) -> usize {
        self.index.data.get_ref().capacity()
            + self.index.records.capacity() * std::mem::size_of::<PageRecord>()
            + self.folded_all.capacity() * std::mem::size_of::<CachedPageFold>()
            + self.document_revision.capacity()
    }

    fn total_bytes(&self) -> usize {
        self.base_bytes().saturating_add(self.folded_all_bytes)
    }

    fn raw_bytes(&self) -> &[u8] {
        self.index.data.get_ref().as_slice()
    }
}

fn fast_sample_hash(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS ^ (bytes.len() as u64);
    hash = hash.wrapping_mul(PRIME);
    if bytes.len() <= 512 {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            hash ^= u64::from_le_bytes(word);
            hash = hash.wrapping_mul(PRIME);
        }
        return hash;
    }
    const SAMPLES: usize = 64;
    let max_start = bytes.len() - 8;
    for i in 0..SAMPLES {
        let pos = (i * max_start) / (SAMPLES - 1);
        let word = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
        hash ^= word;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn page_text_at(
    index: &SearchIndex<Cursor<Vec<u8>>>,
    record_index: usize,
) -> Result<(u32, &str), NativeError> {
    let record = index.records[record_index];
    let end = record
        .offset
        .checked_add(record.byte_len)
        .ok_or_else(|| NativeError::new(NativeErrorCode::Io, "Search index page range overflow"))?;
    let bytes = index
        .data
        .get_ref()
        .get(record.offset..end)
        .ok_or_else(|| NativeError::new(NativeErrorCode::Io, "failed to fill whole buffer"))?;
    let text = std::str::from_utf8(bytes).map_err(|_| {
        NativeError::new(
            NativeErrorCode::CorruptXref,
            "Search index text is not UTF-8",
        )
    })?;
    Ok((record.page_number, text))
}

struct ResidentIndexCache {
    /// Ordered from least-recently-used (front) to most-recently-used (back).
    entries: VecDeque<ResidentIndexEntry>,
    total_bytes: usize,
}

impl ResidentIndexCache {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn evict_all(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn evict_revision(&mut self, document_revision: &str) {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|entry| entry.document_revision == document_revision)
        {
            if let Some(removed) = self.entries.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.total_bytes());
            }
        }
    }

    fn promote_to_mru(&mut self, index: usize) -> &mut ResidentIndexEntry {
        let last = self.entries.len() - 1;
        if index != last {
            let entry = self.entries.remove(index).expect("valid cache index");
            self.entries.push_back(entry);
        }
        self.entries.back_mut().expect("non-empty cache")
    }

    fn insert_or_return(&mut self, entry: ResidentIndexEntry) -> Option<ResidentIndexEntry> {
        let entry_bytes = entry.total_bytes();
        self.evict_revision(&entry.document_revision);
        if entry_bytes > MAX_RESIDENT_CACHE_BYTES {
            return Some(entry);
        }
        while self.entries.len() >= MAX_RESIDENT_CACHE_ENTRIES
            || self.total_bytes.saturating_add(entry_bytes) > MAX_RESIDENT_CACHE_BYTES
        {
            let Some(oldest) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(oldest.total_bytes());
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.push_back(entry);
        None
    }

    /// Searches the MRU entry (the back of `self.entries`), lazily populating
    /// its `MarkScripts::ALL` folded page track within `MAX_RESIDENT_CACHE_BYTES`.
    fn search_mru(&mut self, options: &SearchOptions) -> Result<SearchResponse, NativeError> {
        let matcher = Matcher::new(
            &options.query,
            options.match_case,
            options.whole_word,
            options.use_regex,
        )?;
        let mut results = VecDeque::new();
        let mut truncated = false;
        let mut match_count = 0usize;
        let mut scratch = NormalizerScratch::default();

        let (selected, page_count, coverage) = {
            let entry = self.entries.back().expect("mru entry present");
            let selected: Vec<usize> = (0..entry.index.records.len())
                .filter(|&record_index| {
                    options.pages.as_ref().is_none_or(|pages| {
                        pages.contains(&entry.index.records[record_index].page_number)
                    })
                })
                .collect();
            (
                selected,
                entry.index.meta.page_count,
                entry.index.coverage(),
            )
        };

        for &record_index in &selected {
            // Compute folded text if needed, evicting older entries if that makes room.
            let mut ephemeral: Option<NormalizedText> = None;
            let use_all_cache = matcher.mark_folds == MarkScripts::ALL;

            if use_all_cache {
                let is_uncomputed = matches!(
                    self.entries.back().expect("mru").folded_all[record_index],
                    CachedPageFold::Uncomputed
                );
                if is_uncomputed {
                    let computed = {
                        let entry = self.entries.back().expect("mru");
                        let (_, text) = page_text_at(&entry.index, record_index)?;
                        needs_normalization(text, MarkScripts::ALL).then(|| {
                            NormalizedText::new_with_scratch(text, MarkScripts::ALL, &mut scratch)
                        })
                    };
                    match computed {
                        None => {
                            self.entries.back_mut().expect("mru").folded_all[record_index] =
                                CachedPageFold::Identity;
                        }
                        Some(norm) => {
                            let norm_bytes = norm.heap_bytes();
                            while self.entries.len() > 1
                                && self.total_bytes.saturating_add(norm_bytes)
                                    > MAX_RESIDENT_CACHE_BYTES
                            {
                                if let Some(oldest) = self.entries.pop_front() {
                                    self.total_bytes =
                                        self.total_bytes.saturating_sub(oldest.total_bytes());
                                }
                            }
                            if self.total_bytes.saturating_add(norm_bytes)
                                <= MAX_RESIDENT_CACHE_BYTES
                            {
                                let entry = self.entries.back_mut().expect("mru");
                                entry.folded_all_bytes =
                                    entry.folded_all_bytes.saturating_add(norm_bytes);
                                entry.folded_all[record_index] = CachedPageFold::Normalized(norm);
                                self.total_bytes = self.total_bytes.saturating_add(norm_bytes);
                            } else {
                                ephemeral = Some(norm);
                            }
                        }
                    }
                }
            }

            let entry = self.entries.back().expect("mru");
            let (_, text) = page_text_at(&entry.index, record_index)?;
            let cached_norm = if use_all_cache {
                match &entry.folded_all[record_index] {
                    CachedPageFold::Normalized(norm) => Some(norm),
                    CachedPageFold::Identity | CachedPageFold::Uncomputed => None,
                }
            } else {
                // If the page is already normalized for MarkScripts::ALL, it is
                // normalized for every subset (including MarkScripts::NONE).
                if !matches!(entry.folded_all[record_index], CachedPageFold::Identity)
                    && needs_normalization(text, matcher.mark_folds)
                {
                    ephemeral = Some(NormalizedText::new_with_scratch(
                        text,
                        matcher.mark_folds,
                        &mut scratch,
                    ));
                }
                None
            };
            let normalized = cached_norm.or(ephemeral.as_ref());
            let haystack = normalized.map_or(text, |value| value.text.as_str());
            let mut ascii = None;
            let (mut mapped_byte, mut mapped_utf16) = (0, 0);
            let mut stop_early = false;
            for (page_match_index, (start, end)) in matcher.matches(haystack).enumerate() {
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
                    stop_early = true;
                    break;
                }
                let bytes = match normalized {
                    Some(value) => value.original_byte_range(start, end),
                    None => (start, end),
                };
                let utf16 = if *ascii.get_or_insert_with(|| text.is_ascii()) {
                    bytes
                } else {
                    mapped_utf16 += text[mapped_byte..bytes.0].encode_utf16().count();
                    mapped_byte = bytes.0;
                    (
                        mapped_utf16,
                        mapped_utf16 + text[bytes.0..bytes.1].encode_utf16().count(),
                    )
                };
                results.push_back((record_index, page_match_index, match_index, utf16, bytes));
                if results.len() > options.limit {
                    results.pop_front();
                }
            }
            if stop_early {
                break;
            }
        }

        let entry = self.entries.back().expect("mru");
        let mut kept = Vec::with_capacity(results.len());
        for (record_index, page_match_index, match_index, utf16, bytes) in results {
            let (page_number, text) = page_text_at(&entry.index, record_index)?;
            kept.push(SearchMatch {
                page_number,
                page_match_index,
                match_index,
                start_offset: utf16.0,
                end_offset: utf16.1,
                excerpt: build_excerpt(text, bytes, options.context_chars),
            });
        }
        Ok(SearchResponse {
            results: kept,
            truncated,
            page_count,
            coverage,
        })
    }
}

thread_local! {
    static RESIDENT_CACHE: RefCell<ResidentIndexCache> = const { RefCell::new(ResidentIndexCache::new()) };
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
    LoadIndex { document_revision: String },
    #[serde(rename_all = "camelCase")]
    SearchLoaded {
        document_revision: String,
        #[serde(flatten)]
        search: WireSearchQuery,
    },
    #[serde(rename_all = "camelCase")]
    EvictIndex {
        #[serde(default)]
        document_revision: Option<String>,
    },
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

fn validate_document_revision(document_revision: &str) -> Result<(), NativeError> {
    if document_revision.is_empty() || document_revision.len() > MAX_DOCUMENT_REVISION_BYTES {
        return Err(invalid_request(
            "Search index document revision has an invalid length",
        ));
    }
    Ok(())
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
            RESIDENT_CACHE.with(|cache| cache.borrow_mut().evict_revision(&document_revision));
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
            validate_document_revision(&document_revision)?;
            match load_index_bytes(payload, &document_revision)? {
                None => encode_json(&serde_json::json!({ "stale": true })),
                Some(index) => encode_json(&index.coverage()),
            }
        }
        WasmRequestHeader::LoadIndex { document_revision } => {
            validate_document_revision(&document_revision)?;
            let sample_hash = fast_sample_hash(payload);
            let already_loaded = RESIDENT_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if let Some(pos) = cache.entries.iter().position(|entry| {
                    entry.document_revision == document_revision
                        && entry.sample_hash == sample_hash
                        && entry.raw_bytes() == payload
                }) {
                    cache.promote_to_mru(pos);
                    return true;
                }
                false
            });
            if already_loaded {
                return encode_json(&serde_json::json!({ "loaded": true }));
            }
            match load_index_bytes(payload, &document_revision)? {
                None => {
                    RESIDENT_CACHE
                        .with(|cache| cache.borrow_mut().evict_revision(&document_revision));
                    encode_json(&serde_json::json!({ "stale": true }))
                }
                Some(parsed) => {
                    if payload.len() > MAX_RESIDENT_CACHE_BYTES {
                        RESIDENT_CACHE
                            .with(|cache| cache.borrow_mut().evict_revision(&document_revision));
                        return encode_json(&serde_json::json!({ "loaded": false }));
                    }
                    let entry = ResidentIndexEntry::from_parsed(
                        document_revision,
                        payload,
                        sample_hash,
                        parsed,
                    );
                    let loaded = RESIDENT_CACHE
                        .with(|cache| cache.borrow_mut().insert_or_return(entry).is_none());
                    encode_json(&serde_json::json!({ "loaded": loaded }))
                }
            }
        }
        WasmRequestHeader::SearchLoaded {
            document_revision,
            search,
        } => {
            validate_document_revision(&document_revision)?;
            if !payload.is_empty() {
                return Err(invalid_request(
                    "searchLoaded request must not include an index payload",
                ));
            }
            let options = search.into_options()?;
            let response = RESIDENT_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let Some(pos) = cache
                    .entries
                    .iter()
                    .position(|entry| entry.document_revision == document_revision)
                else {
                    return Ok(None);
                };
                cache.promote_to_mru(pos);
                cache.search_mru(&options).map(Some)
            })?;
            match response {
                None => encode_json(&serde_json::json!({ "notLoaded": true })),
                Some(result) => encode_json(&result),
            }
        }
        WasmRequestHeader::EvictIndex { document_revision } => {
            if let Some(ref revision) = document_revision {
                validate_document_revision(revision)?;
                RESIDENT_CACHE.with(|cache| cache.borrow_mut().evict_revision(revision));
            } else {
                RESIDENT_CACHE.with(|cache| cache.borrow_mut().evict_all());
            }
            encode_json(&serde_json::json!({ "evicted": true }))
        }
        WasmRequestHeader::Search {
            document_revision,
            search,
        } => {
            validate_document_revision(&document_revision)?;
            let options = search.into_options()?;
            let sample_hash = fast_sample_hash(payload);
            let cached_response = RESIDENT_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let pos = cache.entries.iter().position(|entry| {
                    entry.document_revision == document_revision
                        && entry.sample_hash == sample_hash
                        && entry.raw_bytes() == payload
                })?;
                cache.promote_to_mru(pos);
                Some(cache.search_mru(&options))
            });
            if let Some(result) = cached_response {
                return encode_json(&result?);
            }
            match load_index_bytes(payload, &document_revision)? {
                None => {
                    RESIDENT_CACHE
                        .with(|cache| cache.borrow_mut().evict_revision(&document_revision));
                    encode_json(&serde_json::json!({ "stale": true }))
                }
                Some(index) => {
                    if payload.len() <= MAX_RESIDENT_CACHE_BYTES {
                        let entry = ResidentIndexEntry::from_parsed(
                            document_revision,
                            payload,
                            sample_hash,
                            index,
                        );
                        let response = RESIDENT_CACHE.with(|cache| {
                            let mut cache = cache.borrow_mut();
                            match cache.insert_or_return(entry) {
                                None => cache.search_mru(&options),
                                Some(entry) => search_index_borrowed(&entry.index, &options),
                            }
                        })?;
                        encode_json(&response)
                    } else {
                        encode_json(&search_index_borrowed(&index, &options)?)
                    }
                }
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
