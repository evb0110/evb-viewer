//! Read-only `EPPO` v6 file-request runner for `evb-pdf-reader`.
//!
//! Speaks the exact same wire framing as `evb-pdf-page-ops` for:
//! - `OP_READ_VIEWER_DATA` (54), including explicit session `close`
//! - `OP_READ_VIEWER_SLICE` (55)
//!
//! Requires only 2 host callbacks (`source_len` and `source_read`) and enables
//! bounded ISO 32000-1/2 decryption (`ViewerEncryptionPolicy::DecryptBounded`).
use crate::pdf_source::{ByteSource, ViewerSourceSession};
use crate::types::{domain_error, io_domain_error, Result};
use evb_pdf_wasm_support::wasm_request_allocation::WASM_MAX_BUFFER_BYTES;
use evb_pdf_wasm_support::NativeErrorCode;
use std::cell::RefCell;
use std::io::{self, Write};

pub const REQUEST_MAGIC: &[u8; 4] = b"EPPO";
pub const REQUEST_VERSION_FILES: u32 = 6;
pub const U32_BYTES: usize = 4;
pub const FILE_REQUEST_HEADER_BYTES: usize = 24;
pub const BYTES_HEADER_BYTES: usize = 8;

pub const OP_READ_VIEWER_DATA: u32 = 54;
pub const OP_READ_VIEWER_SLICE: u32 = 55;

pub const RESPONSE_JSON: u32 = 5;
pub const RESPONSE_VIEWER_SLICE: u32 = 12;

const MAX_CACHED_VIEWER_SESSIONS: usize = 4;

/// Positional read-only host I/O (2 primitives only: length + positional read).
pub trait ReaderHostIo: Clone {
    fn source_len(&self, source: u32) -> io::Result<u64>;
    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
}

struct ReaderHostSource<H> {
    index: u32,
    host: H,
}

impl<H: ReaderHostIo> ByteSource for ReaderHostSource<H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.source_read(self.index, offset, buffer)
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0u8; len.min(1 << 20) as usize];
        while len > 0 {
            let count = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..count])?;
            output.write_all(&buffer[..count])?;
            offset += count as u64;
            len -= count as u64;
        }
        Ok(())
    }
}

/// Decoded `EPPO` v6 file request.
pub struct ReaderFileRequest<'a> {
    pub operation: u32,
    pub source_count: u32,
    pub session_id: u32,
    pub pages: Vec<u32>,
    pub payload: &'a [u8],
}

fn read_u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes.get(offset..offset + U32_BYTES).ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Truncated PDF reader request",
        )
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub fn parse_file_request(request: &[u8]) -> Result<ReaderFileRequest<'_>> {
    if request.len() < FILE_REQUEST_HEADER_BYTES {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "PDF reader request is shorter than the v6 file header",
        ));
    }
    if &request[0..4] != REQUEST_MAGIC {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid PDF reader request magic",
        ));
    }
    let version = read_u32_at(request, 4)?;
    if version != REQUEST_VERSION_FILES {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!("Unsupported PDF reader request version {version}"),
        ));
    }
    let operation = read_u32_at(request, 8)?;
    let source_count = read_u32_at(request, 12)?;
    let session_id = read_u32_at(request, 16)?;
    let page_count = read_u32_at(request, 20)? as usize;
    let page_list_len = page_count.checked_mul(U32_BYTES).ok_or_else(|| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid PDF reader page count",
        )
    })?;
    let tail_start = FILE_REQUEST_HEADER_BYTES
        .checked_add(page_list_len)
        .filter(|end| *end <= request.len())
        .ok_or_else(|| {
            domain_error(
                NativeErrorCode::InvalidRequest,
                "Invalid PDF reader file request length",
            )
        })?;
    let pages = request[FILE_REQUEST_HEADER_BYTES..tail_start]
        .chunks_exact(U32_BYTES)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect::<Vec<_>>();
    Ok(ReaderFileRequest {
        operation,
        source_count,
        session_id,
        pages,
        payload: &request[tail_start..],
    })
}

fn output_limit_error() -> Box<dyn std::error::Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        "PDF reader WASM output exceeds the admission ceiling",
    )
}

pub fn encode_bytes_response(kind: u32, mut payload: Vec<u8>) -> Result<Vec<u8>> {
    let data_len = u32::try_from(payload.len()).map_err(|_| output_limit_error())?;
    let raw_len = payload.len();
    let framed_len = BYTES_HEADER_BYTES
        .checked_add(raw_len)
        .filter(|length| *length <= WASM_MAX_BUFFER_BYTES)
        .ok_or_else(output_limit_error)?;
    payload
        .try_reserve_exact(BYTES_HEADER_BYTES)
        .map_err(|_| output_limit_error())?;
    payload.resize(framed_len, 0);
    payload.copy_within(0..raw_len, BYTES_HEADER_BYTES);
    payload[0..4].copy_from_slice(&kind.to_le_bytes());
    payload[4..8].copy_from_slice(&data_len.to_le_bytes());
    Ok(payload)
}

pub fn finish_framed_bytes(kind: u32, mut framed: Vec<u8>) -> Result<Vec<u8>> {
    let raw_len = framed
        .len()
        .checked_sub(BYTES_HEADER_BYTES)
        .ok_or_else(output_limit_error)?;
    if framed.len() > WASM_MAX_BUFFER_BYTES {
        return Err(output_limit_error());
    }
    let data_len = u32::try_from(raw_len).map_err(|_| output_limit_error())?;
    framed[0..4].copy_from_slice(&kind.to_le_bytes());
    framed[4..8].copy_from_slice(&data_len.to_le_bytes());
    Ok(framed)
}

/// Stateful runner caching up to 4 open `ViewerSourceSession` instances keyed
/// by monotonic host session ID.
pub struct ReaderRequestRunner<H> {
    host: H,
    sessions: RefCell<Vec<(u32, ViewerSourceSession<ReaderHostSource<H>>)>>,
}

impl<H: ReaderHostIo> ReaderRequestRunner<H> {
    pub fn new(host: H) -> Self {
        Self {
            host,
            sessions: RefCell::new(Vec::new()),
        }
    }

    pub fn execute_raw(&self, request: &[u8]) -> Result<Vec<u8>> {
        let parsed = parse_file_request(request)?;
        self.execute(parsed)
    }

    pub fn execute(&self, request: ReaderFileRequest<'_>) -> Result<Vec<u8>> {
        let ReaderFileRequest {
            operation,
            source_count,
            session_id,
            pages,
            payload,
        } = request;

        // Explicit session close: op 54, non-zero session_id, 0 sources, 0 pages, tail = "close".
        if operation == OP_READ_VIEWER_DATA
            && session_id != 0
            && source_count == 0
            && pages.is_empty()
            && payload == b"close"
        {
            self.sessions
                .borrow_mut()
                .retain(|(id, _)| *id != session_id);
            return encode_bytes_response(RESPONSE_JSON, b"{}".to_vec());
        }

        match operation {
            OP_READ_VIEWER_DATA => {
                if source_count != 1 || !pages.is_empty() || payload.is_empty() {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "readViewerData requires one source, no pages, and a JSON query payload",
                    ));
                }
                let len = self.host.source_len(0).map_err(io_domain_error)?;
                let output = self
                    .with_session(session_id, len, |session| session.read_viewer_data(payload))?;
                encode_bytes_response(RESPONSE_JSON, output)
            }
            OP_READ_VIEWER_SLICE => {
                if source_count != 1 || pages.len() != 1 || pages[0] == 0 || payload.is_empty() {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "readViewerSlice requires one source, one 1-based page number, and a JSON options payload",
                    ));
                }
                let len = self.host.source_len(0).map_err(io_domain_error)?;
                let framed = self.with_session(session_id, len, |session| {
                    session.read_viewer_slice_with_prefix(pages[0], payload, BYTES_HEADER_BYTES)
                })?;
                finish_framed_bytes(RESPONSE_VIEWER_SLICE, framed)
            }
            other => Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!("Unsupported PDF reader operation {other}"),
            )),
        }
    }

    fn with_session<T>(
        &self,
        session_id: u32,
        len: u64,
        work: impl FnOnce(&mut ViewerSourceSession<ReaderHostSource<H>>) -> Result<T>,
    ) -> Result<T> {
        let source = ReaderHostSource {
            index: 0,
            host: self.host.clone(),
        };
        if session_id == 0 {
            let mut session = ViewerSourceSession::request_decrypting(source, len)?;
            return work(&mut session);
        }
        let cached = {
            let mut sessions = self.sessions.borrow_mut();
            sessions
                .iter()
                .position(|(id, _)| *id == session_id)
                .map(|index| sessions.remove(index).1)
        };
        let mut session = match cached {
            Some(session) if session.source_len() == len => session,
            _ => ViewerSourceSession::persistent_decrypting(source, len)?,
        };
        let result = work(&mut session)?;
        session.finish_request();
        let mut sessions = self.sessions.borrow_mut();
        sessions.retain(|(id, _)| *id != session_id);
        if sessions.len() >= MAX_CACHED_VIEWER_SESSIONS {
            sessions.remove(0);
        }
        sessions.push((session_id, session));
        Ok(result)
    }
}
