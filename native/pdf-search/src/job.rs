//! Desktop file jobs. The renderer uses the same matcher without linking the PDF reader.
use crate::{
    invalid_request, parse_binary_pages, parse_index, read_binary_pages, search_index,
    search_resident, too_large, validate_serialized_index_layout, write_index_header_and_records,
    Coverage, SearchResponse, TextBudget, WireSearchQuery, MAX_INDEX_BYTES, RESIDENT_INDEX,
    RESIDENT_INDEX_MAX_BYTES,
};
use evb_native_support::{
    job::{Host, Input},
    NativeError, NativeErrorCode,
};
use evb_pdf_reader::{
    pdf_source::{
        viewer::{ReaderQuery, ViewerSourceSession},
        ByteSource,
    },
    viewer_text::{TextBox, TextOptions},
};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    io::{self, Write},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SearchTask {
    Clear,
    Index {
        revision: String,
        page_count: Option<u32>,
    },
    Lookup {
        revision: String,
        query: Option<WireSearchQuery>,
    },
    Pages {
        revision: String,
        offset: u64,
        length: usize,
        query: WireSearchQuery,
    },
    Text {
        purpose: TextPurpose,
        pages: Vec<u32>,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum TextPurpose {
    Catalog,
    VisibleSearch,
    OcrProbe,
    AppendedBoxes,
}

#[derive(Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(tag = "op", content = "value", rename_all = "camelCase")]
pub enum SearchReport {
    Cleared,
    Stale,
    Coverage(Coverage),
    Matches(SearchResponse),
    Text(u32),
}

pub fn run(host: &impl Host, task: &SearchTask) -> Result<SearchReport> {
    match task {
        SearchTask::Clear => {
            RESIDENT_INDEX.with_borrow_mut(|cache| *cache = None);
            Ok(SearchReport::Cleared)
        }
        SearchTask::Text { purpose, pages } => extract(host, host.input_len(0)?, *purpose, pages),
        SearchTask::Lookup { revision, query } => {
            let size = host.input_len(0)?;
            if size > MAX_INDEX_BYTES as u64 {
                return Ok(SearchReport::Stale);
            }
            let options = query
                .clone()
                .map(WireSearchQuery::into_options)
                .transpose()?;
            if let Some(options) = &options {
                if size <= RESIDENT_INDEX_MAX_BYTES as u64 {
                    let bytes = host.input(0)?;
                    let response = RESIDENT_INDEX.with_borrow_mut(|resident| {
                        search_resident(
                            resident,
                            &bytes,
                            revision,
                            options,
                            RESIDENT_INDEX_MAX_BYTES,
                        )
                    })?;
                    return Ok(response.map_or(SearchReport::Stale, SearchReport::Matches));
                }
            }
            let input = Input::open(host, 0)?;
            match parse_index(input, size as usize, revision) {
                Ok(Some(mut index)) => Ok(match options {
                    Some(options) => SearchReport::Matches(search_index(&mut index, &options)?),
                    None => SearchReport::Coverage(index.coverage()),
                }),
                Ok(None) => Ok(SearchReport::Stale),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    Ok(SearchReport::Stale)
                }
                Err(error) => Err(error.into()),
            }
        }
        SearchTask::Index {
            revision,
            page_count,
        } => {
            let size = host.input_len(0)?;
            if size > MAX_INDEX_BYTES as u64 {
                return Err(too_large("Page records exceed index budget").into());
            }
            let bytes = host.input(0)?;
            let pages = parse_binary_pages(&bytes, *page_count, revision, TextBudget::default())?;
            let (rev_len, count, _) = validate_serialized_index_layout(
                revision,
                pages.pages.len(),
                pages.total_text_bytes,
            )?;
            let mut header = Vec::new();
            write_index_header_and_records(
                &mut header,
                pages.meta,
                revision,
                rev_len,
                count,
                pages
                    .pages
                    .iter()
                    .map(|&(number, text)| (number, text.len())),
            )?;
            let mut file = io::BufWriter::with_capacity(64 * 1024, host.create("output")?);
            file.write_all(&header)?;
            for &(_, text) in &pages.pages {
                file.write_all(text.as_bytes())?;
            }
            file.flush()?;
            Ok(SearchReport::Coverage(pages.coverage()))
        }
        SearchTask::Pages {
            revision,
            offset,
            length,
            query,
        } => {
            if *length > MAX_INDEX_BYTES
                || *length as u64 > host.input_len(0)?.saturating_sub(*offset)
            {
                return Err(invalid_request("Invalid page record range").into());
            }
            let mut bytes = vec![0; *length];
            host.read_at(0, *offset, &mut bytes)?;
            let mut index = read_binary_pages(&bytes, None, revision, TextBudget::default())?;
            Ok(SearchReport::Matches(search_index(
                &mut index,
                &query.clone().into_options()?,
            )?))
        }
    }
}

// A supersession probe sees the staged increment as a continuation of the
// immutable PDF. Neither input needs copying into a combined document.
struct Source<'a, H> {
    host: &'a H,
    base: u64,
    len: u64,
}

impl<H: Host> ByteSource for Source<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if offset > self.len || buffer.len() as u64 > self.len - offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = self.base.saturating_sub(offset).min(buffer.len() as u64) as usize;
        if n > 0 {
            self.host.read_at(0, offset, &mut buffer[..n])?;
        }
        if n < buffer.len() {
            self.host
                .read_at(1, offset + n as u64 - self.base, &mut buffer[n..])?;
        }
        Ok(())
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0; len.min(65536) as usize];
        while len > 0 {
            let n = len.min(buffer.len() as u64);
            self.read_at(offset, &mut buffer[..n as usize])?;
            output.write_all(&buffer[..n as usize])?;
            offset += n;
            len -= n;
        }
        Ok(())
    }
}

/// The reader's reply for a page whose text it cannot read.
const UNREADABLE: &[u8] = br#"{"kind":"unsupported"}"#;

fn extract(
    host: &impl Host,
    base: u64,
    purpose: TextPurpose,
    pages: &[u32],
) -> Result<SearchReport> {
    let len = if purpose == TextPurpose::AppendedBoxes {
        base.checked_add(host.input_len(1)?)
            .ok_or_else(|| too_large("PDF size overflow"))?
    } else {
        base
    };
    let mut reader = ViewerSourceSession::persistent_decrypting(Source { host, base, len }, len)?;
    // Visible search and the catalog consume one full page at a time.
    // OCR probes and appended-box verification retain their existing policy.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    if matches!(purpose, TextPurpose::VisibleSearch | TextPurpose::Catalog) {
        reader.use_desktop_limits();
    }
    let document = reader.execute_reader_query(ReaderQuery::Document, Some(""))?;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Document {
        page_count: u32,
    }
    let Document { page_count } = serde_json::from_slice(&document)?;
    let options = match purpose {
        TextPurpose::AppendedBoxes => TextOptions::default(),
        TextPurpose::VisibleSearch => TextOptions {
            omit_unmapped_text: true,
            include_marked_content: true,
            disable_normalization: true,
            ..TextOptions::default()
        },
        TextPurpose::Catalog | TextPurpose::OcrProbe => TextOptions {
            text_box: TextBox::Media,
            include_annotation_text: true,
            apply_actual_text: true,
            disable_normalization: true,
            include_marked_content: purpose == TextPurpose::Catalog,
            omit_unmapped_text: purpose == TextPurpose::Catalog,
            ..TextOptions::default()
        },
    };
    // Keep the reader's original JSON on disk. The shared renderer projection
    // consumes one page at a time, including MCIDs for tagged-table vetoes.
    let mut file = io::BufWriter::with_capacity(64 * 1024, host.create("output")?);
    #[derive(Deserialize)]
    struct PageStructureFlag {
        #[serde(default, rename = "hasStructure")]
        has_structure: bool,
    }
    let mut bytes = 0;
    for &page_number in pages {
        if page_number == 0 {
            return Err(invalid_request("Page numbers start at 1").into());
        }
        if page_number > page_count {
            break;
        }
        let geometry = reader.execute_reader_query(ReaderQuery::Page { page_number }, Some(""))?;
        let text = reader.execute_reader_query(
            ReaderQuery::Text {
                page_number,
                options: options.clone(),
            },
            Some(""),
        );
        let text = match text {
            Ok(text) => text,
            Err(error) if matches!(purpose, TextPurpose::OcrProbe | TextPurpose::AppendedBoxes) => {
                serde_json::to_vec(&serde_json::json!({"error":error.to_string()}))?
            }
            // A damaged object costs its own page, like any page without readable text.
            Err(error)
                if error
                    .downcast_ref::<NativeError>()
                    .is_some_and(|error| error.code == NativeErrorCode::CorruptXref) =>
            {
                UNREADABLE.to_vec()
            }
            Err(error) => return Err(error),
        };
        let structure = if purpose == TextPurpose::Catalog
            && serde_json::from_slice::<PageStructureFlag>(&geometry)?.has_structure
        {
            reader
                .execute_reader_query(ReaderQuery::Structure { page_number }, Some(""))
                .ok()
        } else {
            None
        };
        file.write_all(b"[")?;
        for value in [&geometry, &text] {
            file.write_all(value)?;
            file.write_all(b",")?;
            bytes += value.len();
        }
        let tree = structure.as_deref().unwrap_or(b"null");
        file.write_all(tree)?;
        file.write_all(b"]\n")?;
        bytes += tree.len();
        reader.finish_request();
        host.progress(page_number, page_count)?;
        if bytes >= 16 * 1024 * 1024 {
            break;
        }
    }
    file.flush()?;
    Ok(SearchReport::Text(page_count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// One PDF in memory, whose bytes from `lost` on cannot be read.
    struct Memory {
        pdf: Vec<u8>,
        lost: std::ops::Range<u64>,
        output: RefCell<Vec<u8>>,
    }

    struct Output<'a>(&'a RefCell<Vec<u8>>);

    impl Write for Output<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Host for Memory {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Ok(self.pdf.len() as u64)
        }

        fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            if self.lost.contains(&offset) {
                return Err(io::Error::other("the drive is gone"));
            }
            let start = offset as usize;
            buffer.copy_from_slice(&self.pdf[start..start + buffer.len()]);
            Ok(())
        }

        fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(Output(&self.output)))
        }

        fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn rename(&self, _: &str, _: &str) -> io::Result<()> {
            Ok(())
        }

        fn remove(&self, _: &str) -> io::Result<()> {
            Ok(())
        }

        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }

        fn workers(&self) -> usize {
            1
        }
    }

    /// Pages "First" and "Second", each with a font of its own, and where the
    /// first page's font starts. `misplaced` points that font's cross-reference
    /// entry at the second one.
    fn two_pages(misplaced: bool) -> (Vec<u8>, u64) {
        let page = |font, contents| {
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
                 /Resources << /Font << /F {font} 0 R >> >> /Contents {contents} 0 R >>"
            )
        };
        let shown = |text| {
            let body = format!("BT /F 12 Tf 20 100 Td ({text}) Tj ET");
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
        };
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (number, body) in [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
            page(5, 7),
            page(6, 8),
            font.to_owned(),
            font.to_owned(),
            shown("First"),
            shown("Second"),
        ]
        .into_iter()
        .enumerate()
        {
            offsets.push(pdf.len() as u64);
            write!(pdf, "{} 0 obj\n{body}\nendobj\n", number + 1).unwrap();
        }
        let first_font = offsets[4];
        if misplaced {
            offsets[4] = offsets[5];
        }
        let xref = pdf.len();
        write!(pdf, "xref\n0 9\n0000000000 65535 f \n").unwrap();
        for offset in offsets {
            write!(pdf, "{offset:010} 00000 n \n").unwrap();
        }
        write!(
            pdf,
            "trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .unwrap();
        (pdf, first_font)
    }

    fn texts(
        pdf: Vec<u8>,
        lost: std::ops::Range<u64>,
        purpose: TextPurpose,
    ) -> Result<Vec<serde_json::Value>> {
        let host = Memory {
            pdf,
            lost,
            output: RefCell::default(),
        };
        run(
            &host,
            &SearchTask::Text {
                purpose,
                pages: vec![1, 2],
            },
        )?;
        let output = host.output.into_inner();
        Ok(output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice::<serde_json::Value>(line).unwrap()[1].take())
            .collect())
    }

    #[test]
    fn a_damaged_page_leaves_the_text_of_the_others() {
        for purpose in [TextPurpose::VisibleSearch, TextPurpose::Catalog] {
            let whole = texts(two_pages(false).0, 0..0, purpose).unwrap();
            assert_eq!(whole[0]["content"]["items"][0]["str"], "First");
            let damaged = texts(two_pages(true).0, 0..0, purpose).unwrap();
            assert_eq!(damaged[0], serde_json::json!({"kind": "unsupported"}));
            assert_eq!(damaged[1], whole[1]);
        }
    }

    #[test]
    fn a_page_that_cannot_be_read_from_the_drive_ends_the_job() {
        let (pdf, font) = two_pages(false);
        // The reader starts an object's read up to two bytes early.
        let lost = font - 2..font + 1;
        assert!(texts(pdf, lost, TextPurpose::VisibleSearch).is_err());
    }
}
