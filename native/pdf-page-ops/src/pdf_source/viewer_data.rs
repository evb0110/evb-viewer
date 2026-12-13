//! EVB-specific viewer query dispatcher (adding `stampSize` and `sourceDpi`
//! on top of `evb_pdf_reader`'s standard viewer queries while preserving
//! `ViewerEncryptionPolicy::RefuseEncrypted` on `evb-pdf-page-ops.wasm`).
use super::{dpi, stamp, Reference, ViewerSourceSession};
use crate::pdf_source::ByteSource;
use crate::types::Result;
use crate::viewer_text::TextOptions;
use evb_pdf_reader::pdf_source::viewer::data::{serialize_viewer_data_response, ReaderQuery};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum EvbQuery {
    Document,
    Page {
        page_number: u32,
    },
    Annotations {
        page_number: u32,
        intent: String,
        #[serde(default)]
        include_link_text: bool,
        start_index: Option<usize>,
    },
    StampSize {
        page_number: u32,
        r#ref: Reference,
    },
    SourceDpi {
        page_number: u32,
    },
    Structure {
        page_number: u32,
    },
    Labels,
    Outline,
    Metadata,
    Destination {
        name: String,
    },
    PageIndex {
        r#ref: Reference,
    },
    Text {
        page_number: u32,
        options: TextOptions,
    },
}

#[cfg(test)]
pub(crate) fn read_viewer_data<S: ByteSource>(source: S, len: u64, tail: &[u8]) -> Result<Vec<u8>> {
    let mut session = ViewerSourceSession::request(source, len)?;
    evb_read_viewer_data(&mut session, tail)
}

pub(crate) fn evb_read_viewer_data<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    tail: &[u8],
) -> Result<Vec<u8>> {
    let query: EvbQuery = crate::parse_json_sidecar_bytes(tail, "viewer query")?;
    match query {
        EvbQuery::StampSize {
            page_number,
            r#ref: reference,
        } => {
            let response = stamp::read_stamp_size(
                &session.source,
                session.len,
                &mut session.indexes,
                page_number,
                (reference.num, reference.gen),
            )?;
            serialize_viewer_data_response(&response)
        }
        EvbQuery::SourceDpi { page_number } => {
            let response = dpi::source_dpi(session, page_number)?;
            serialize_viewer_data_response(&response)
        }
        EvbQuery::Document => session.execute_reader_query(ReaderQuery::Document, None),
        EvbQuery::Page { page_number } => {
            session.execute_reader_query(ReaderQuery::Page { page_number }, None)
        }
        EvbQuery::Annotations {
            page_number,
            intent,
            include_link_text,
            start_index,
        } => session.execute_reader_query(
            ReaderQuery::Annotations {
                page_number,
                intent,
                include_link_text,
                start_index,
            },
            None,
        ),
        EvbQuery::Structure { page_number } => {
            session.execute_reader_query(ReaderQuery::Structure { page_number }, None)
        }
        EvbQuery::Labels => session.execute_reader_query(ReaderQuery::Labels, None),
        EvbQuery::Outline => session.execute_reader_query(ReaderQuery::Outline, None),
        EvbQuery::Metadata => session.execute_reader_query(ReaderQuery::Metadata, None),
        EvbQuery::Destination { name } => {
            session.execute_reader_query(ReaderQuery::Destination { name }, None)
        }
        EvbQuery::PageIndex { r#ref } => {
            session.execute_reader_query(ReaderQuery::PageIndex { r#ref }, None)
        }
        EvbQuery::Text {
            page_number,
            options,
        } => session.execute_reader_query(
            ReaderQuery::Text {
                page_number,
                options,
            },
            None,
        ),
    }
}
