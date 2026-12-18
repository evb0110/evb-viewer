use evb_native_support::{
    wasm_request_allocation::{
        WasmRequestAllocation, WASM_MAX_BUFFER_BYTES, WASM_REQUEST_ALLOCATION_ABI_VERSION,
    },
    NativeErrorCode, NativeErrorEnvelope,
};
use std::{cell::RefCell, slice};

use crate::Session;

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::default());
    static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(WASM_MAX_BUFFER_BYTES) };
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn evb_djvu_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

/// Frees the active request allocation returned by `evb_djvu_alloc`.
///
/// # Safety
/// `pointer` and `byte_length` must match the currently live allocation from
/// `evb_djvu_alloc`.
#[no_mangle]
pub unsafe extern "C" fn evb_djvu_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
    clear_last_result();
}

/// Runs a binary-framed DjVu request stored in the active allocation.
///
/// # Safety
/// `request_pointer` must point to `request_len` initialized bytes returned by
/// `evb_djvu_alloc`.
#[no_mangle]
pub unsafe extern "C" fn evb_djvu_run(request_pointer: *const u8, request_len: usize) -> i32 {
    clear_last_result();
    if request_pointer.is_null() || request_len == 0 || request_len > WASM_MAX_BUFFER_BYTES {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "DjVu WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "DjVu WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    let request = slice::from_raw_parts(request_pointer, request_len);
    match std::panic::catch_unwind(|| SESSION.with(|s| s.borrow_mut().request(request))) {
        Ok(Ok(output)) => {
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Ok(Err(error)) => {
            set_error_envelope(NativeErrorEnvelope {
                code: NativeErrorCode::InvalidRequest,
                message: error.to_string(),
            });
            -1
        }
        Err(payload) => {
            set_error_envelope(NativeErrorEnvelope::from_panic(payload));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn evb_djvu_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_djvu_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[no_mangle]
pub extern "C" fn evb_djvu_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_djvu_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

fn set_error_envelope(envelope: NativeErrorEnvelope) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = envelope.to_json().into_bytes());
}

fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| slot.borrow_mut().clear());
}
