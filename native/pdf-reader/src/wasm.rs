//! Dedicated `evb-pdf-reader.wasm` cdylib entrypoints (2 host imports only).
//!
//! Imports:
//! - `evb_host::evb_host_source_len(i32) -> f64`
//! - `evb_host::evb_host_source_read(i32, f64, i32, i32) -> i32`
//!
//! Exports:
//! - `evb_wasm_request_allocation_abi_version`
//! - `evb_pdf_reader_alloc`
//! - `evb_pdf_reader_free`
//! - `evb_pdf_reader_run`
//! - `evb_pdf_reader_output_ptr`
//! - `evb_pdf_reader_output_len`
//! - `evb_pdf_reader_error_ptr`
//! - `evb_pdf_reader_error_len`
#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
use crate::reader_runner::{ReaderHostIo, ReaderRequestRunner};
#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
use evb_pdf_wasm_support::{
    wasm_request_allocation::{
        WasmRequestAllocation, WASM_MAX_BUFFER_BYTES, WASM_REQUEST_ALLOCATION_ABI_VERSION,
    },
    NativeErrorCode, NativeErrorEnvelope,
};
#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
use std::{cell::RefCell, io, slice};

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[link(wasm_import_module = "evb_host")]
extern "C" {
    fn evb_host_source_len(source: u32) -> f64;
    fn evb_host_source_read(source: u32, offset: f64, pointer: *mut u8, len: usize) -> i32;
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[derive(Clone, Copy)]
struct WasmReaderHost;

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
impl ReaderHostIo for WasmReaderHost {
    fn source_len(&self, source: u32) -> io::Result<u64> {
        let len = unsafe { evb_host_source_len(source) };
        if !len.is_finite() || len < 0.0 {
            return Err(io::Error::other("The host has no such source"));
        }
        Ok(len as u64)
    }

    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let status = unsafe {
            evb_host_source_read(source, offset as f64, buffer.as_mut_ptr(), buffer.len())
        };
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::other("The host could not read the PDF source"))
        }
    }
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
thread_local! {
    static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(WASM_MAX_BUFFER_BYTES) };
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static RUNNER: ReaderRequestRunner<WasmReaderHost> = ReaderRequestRunner::new(WasmReaderHost);
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Vec::new());
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
fn set_error_envelope(envelope: NativeErrorEnvelope) {
    let encoded = envelope.to_json();
    LAST_ERROR.with(|slot| *slot.borrow_mut() = encoded.into_bytes());
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_pdf_reader_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub unsafe extern "C" fn evb_pdf_reader_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub unsafe extern "C" fn evb_pdf_reader_run(request_pointer: *const u8, request_len: usize) -> i32 {
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > WASM_MAX_BUFFER_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "PDF reader WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "PDF reader WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    match std::panic::catch_unwind(|| RUNNER.with(|runner| runner.execute_raw(request))) {
        Ok(Ok(output)) if output.len() <= WASM_MAX_BUFFER_BYTES => {
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Ok(Ok(_)) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::TooLarge,
                message: "PDF reader WASM output exceeds the admission ceiling".to_string(),
            });
            -1
        }
        Ok(Err(error)) => {
            set_error_envelope(NativeErrorEnvelope::from_error(error.as_ref()));
            -1
        }
        Err(_) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::Panic,
                message: "PDF reader WASM operation panicked".to_string(),
            });
            -1
        }
    }
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_pdf_reader_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_pdf_reader_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_pdf_reader_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
pub extern "C" fn evb_pdf_reader_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

/// Unreachable `getrandom` custom-backend stub for `evb-pdf-reader.wasm`.
/// `lopdf::encryption::crypt_filters::AesCryptFilter::encrypt` sits in the
/// `dyn CryptFilter` vtable even during read-only decryption; returning
/// `getrandom::Error::UNSUPPORTED` (`1 << 16`) satisfies the linker with zero
/// host imports and zero direct `getrandom` dependency.
#[cfg(all(feature = "wasm", target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
unsafe extern "Rust" fn __getrandom_v03_custom(
    _dest: *mut u8,
    _len: usize,
) -> std::result::Result<(), std::num::NonZeroI32> {
    // SAFETY: `1 << 16` (`getrandom::Error::UNSUPPORTED`) is non-zero.
    Err(unsafe { std::num::NonZeroI32::new_unchecked(1 << 16) })
}
