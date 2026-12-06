//! The wasm32 imports and file-request framing.
use crate::wasm_abi::*;
use crate::{FileOperation, FileRequest, FileRequestIo, FileRequestRunner, Result};
use std::io;

// Offsets are f64 so that the host needs no BigInt; they are exact below 2^53.
#[link(wasm_import_module = "evb_host")]
extern "C" {
    fn evb_host_source_len(source: u32) -> f64;
    fn evb_host_source_read(source: u32, offset: f64, pointer: *mut u8, len: usize) -> i32;
    /// Asks the host to copy `len` bytes of `source` at `offset` to the sink at `at`.
    fn evb_host_source_copy(source: u32, offset: f64, len: f64, at: f64) -> i32;
    fn evb_host_sink_write(at: f64, pointer: *const u8, len: usize) -> i32;
    fn evb_host_sink_read(offset: f64, pointer: *mut u8, len: usize) -> i32;
}

fn host_result(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(
            "The host could not read or write the file",
        ))
    }
}

#[derive(Clone, Copy)]
struct WasmHost;

impl FileRequestIo for WasmHost {
    fn source_len(&self, source: u32) -> io::Result<u64> {
        let len = unsafe { evb_host_source_len(source) };
        if !len.is_finite() || len < 0.0 {
            return Err(io::Error::other("The host has no such source"));
        }
        Ok(len as u64)
    }

    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        // SAFETY: the host writes at most buffer.len() bytes at its pointer.
        host_result(unsafe {
            evb_host_source_read(source, offset as f64, buffer.as_mut_ptr(), buffer.len())
        })
    }

    fn source_copy(&self, source: u32, offset: u64, len: u64, at: u64) -> io::Result<bool> {
        host_result(unsafe { evb_host_source_copy(source, offset as f64, len as f64, at as f64) })?;
        Ok(true)
    }

    fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()> {
        // SAFETY: the host reads at most buffer.len() bytes at its pointer.
        host_result(unsafe { evb_host_sink_write(offset as f64, buffer.as_ptr(), buffer.len()) })
    }

    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        // SAFETY: the host writes at most buffer.len() bytes at its pointer.
        host_result(unsafe { evb_host_sink_read(offset as f64, buffer.as_mut_ptr(), buffer.len()) })
    }
}

thread_local! {
    static FILE_REQUEST_RUNNER: FileRequestRunner<WasmHost> = FileRequestRunner::new(WasmHost);
}

/// Whether `request` uses FILE_REQUEST_HEADER framing.
pub(crate) fn is_file_request(request: &[u8]) -> bool {
    request.get(FILE_REQUEST_HEADER.magic..FILE_REQUEST_HEADER.version)
        == Some(REQUEST_MAGIC.as_slice())
        && read_u32_at(request, FILE_REQUEST_HEADER.version)
            .is_ok_and(|version| version == REQUEST_VERSION_FILES)
}

pub(crate) fn run_file_request(request: &[u8]) -> Result<Vec<u8>> {
    let operation = read_u32_at(request, FILE_REQUEST_HEADER.operation)?;
    let source_count = read_u32_at(request, FILE_REQUEST_HEADER.source_count)?;
    let after_page = read_u32_at(request, FILE_REQUEST_HEADER.after_page)?;
    let page_list_len = read_usize_at(request, FILE_REQUEST_HEADER.page_count, "page_count")?
        .checked_mul(U32_BYTES)
        .ok_or("Invalid page-op WASM page count")?;
    let tail_start = FILE_REQUEST_HEADER
        .bytes
        .checked_add(page_list_len)
        .filter(|end| *end <= request.len())
        .ok_or("Invalid page-op WASM file request length")?;
    let pages = request[FILE_REQUEST_HEADER.bytes..tail_start]
        .chunks_exact(U32_BYTES)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect::<Vec<_>>();
    let tail = &request[tail_start..];
    FILE_REQUEST_RUNNER.with(|runner| {
        runner.execute(FileRequest {
            operation: FileOperation::try_from(operation)?,
            source_count,
            after_page,
            pages: &pages,
            payload: tail,
        })
    })
}
