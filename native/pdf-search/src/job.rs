//! Desktop file jobs. The renderer uses the same matcher without linking the PDF reader.
use crate::{
    invalid_request, parse_binary_pages, parse_index, read_binary_pages, search_index,
    search_resident, too_large, validate_serialized_index_layout, write_index_header_and_records,
    Coverage, SearchResponse, TextBudget, WireSearchQuery, MAX_INDEX_BYTES, RESIDENT_INDEX,
    RESIDENT_INDEX_MAX_BYTES,
};
use evb_native_support::job::{Host, Input};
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
            text_box: TextBox::Visible,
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
