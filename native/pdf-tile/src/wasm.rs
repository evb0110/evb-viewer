use std::{
    cell::RefCell,
    panic::{catch_unwind, AssertUnwindSafe},
    slice,
    sync::Arc,
};

use evb_native_support::{
    wasm_request_allocation::{
        WasmRequestAllocation, WASM_MAX_BUFFER_BYTES, WASM_REQUEST_ALLOCATION_ABI_VERSION,
    },
    NativeError, NativeErrorCode, NativeErrorEnvelope,
};

use crate::{request_operation, TileSession, OP_OPEN, REQUEST_HEADER_BYTES};

struct PdfFrame(Arc<Vec<u8>>);

impl AsRef<[u8]> for PdfFrame {
    fn as_ref(&self) -> &[u8] {
        &self.0[REQUEST_HEADER_BYTES..]
    }
}

const ENGINE_FAULT: i32 = -2;
const MAX_ERROR_MESSAGE_BYTES: usize = 1024;

thread_local! {
    static REQUEST_ALLOCATION: WasmRequestAllocation = const { WasmRequestAllocation::new(WASM_MAX_BUFFER_BYTES) };
    static LAST_OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static SESSION: RefCell<TileSession> = const { RefCell::new(TileSession::new()) };
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_pdf_tile_alloc(len: usize) -> *mut u8 {
    REQUEST_ALLOCATION.with(|allocation| allocation.allocate(len))
}

/// Frees the active request allocation returned by `evb_pdf_tile_alloc`.
///
/// # Safety
/// `pointer` and `byte_length` must match the currently live allocation from
/// `evb_pdf_tile_alloc`.
#[allow(unsafe_code)]
#[no_mangle]
pub unsafe extern "C" fn evb_pdf_tile_free(pointer: *mut u8, byte_length: usize) {
    REQUEST_ALLOCATION.with(|allocation| allocation.free(pointer, byte_length));
}

/// Runs a binary-framed `EVPT` v1 tile request stored in the active allocation.
///
/// Returns `0` on success (result bytes at `evb_pdf_tile_output_ptr`/`evb_pdf_tile_output_len`),
/// `-1` on a typed bounded error (JSON `NativeErrorEnvelope` at error ptr/len), or
/// `-2` on an engine fault (Rust panic).
///
/// # Safety
/// `request_pointer` must point to `request_len` initialized bytes returned by
/// `evb_pdf_tile_alloc`. The caller gives up write access on dispatch.
/// The open session can retain the immutable PDF bytes after the matching free.
#[allow(unsafe_code)]
#[no_mangle]
pub unsafe extern "C" fn evb_pdf_tile_run(request_pointer: *const u8, request_len: usize) -> i32 {
    let mut reusable_output = LAST_OUTPUT.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Vec::new());

    if request_pointer.is_null() || request_len == 0 {
        drop(reusable_output);
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "PDF tile WASM request pointer or length is empty".to_string(),
        });
        return -1;
    }
    if request_len > WASM_MAX_BUFFER_BYTES {
        drop(reusable_output);
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::TooLarge,
            message: "PDF tile WASM request exceeds the admission ceiling".to_string(),
        });
        return -1;
    }
    if !REQUEST_ALLOCATION.with(|allocation| allocation.matches(request_pointer, request_len)) {
        drop(reusable_output);
        set_error_envelope(NativeErrorEnvelope {
            code: NativeErrorCode::InvalidRequest,
            message: "PDF tile WASM request does not match the live allocation".to_string(),
        });
        return -1;
    }
    dispatch_checked(|| {
        // SAFETY: the matching live allocation is initialized by the host.
        let request = unsafe { slice::from_raw_parts(request_pointer, request_len) };
        let operation = request_operation(request)?;
        if operation != OP_OPEN {
            SESSION.with(|slot| {
                slot.borrow_mut()
                    .handle_operation_into(operation, request, &mut reusable_output)
            })?;
            return Ok(reusable_output);
        }
        // Release any previous tile output allocation on OP_OPEN.
        drop(reusable_output);
        // The borrow used to check the header ends before transfer. The
        // allocation and the session can now release their shares independently.
        let bytes = REQUEST_ALLOCATION
            .with(|allocation| unsafe {
                allocation.share_initialized(request_pointer, request_len)
            })
            .ok_or_else(|| crate::invalid_request("PDF tile request is no longer live"))?;
        SESSION.with(|slot| {
            slot.borrow_mut()
                .open_pdf_data(Arc::new(PdfFrame(bytes)).into())
        })?;
        Ok(Vec::new())
    })
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_pdf_tile_output_ptr() -> *const u8 {
    LAST_OUTPUT.with(|slot| slot.borrow().as_ptr())
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_pdf_tile_output_len() -> usize {
    LAST_OUTPUT.with(|slot| slot.borrow().len())
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_pdf_tile_error_ptr() -> *const u8 {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn evb_pdf_tile_error_len() -> usize {
    LAST_ERROR.with(|slot| slot.borrow().len())
}

fn dispatch_checked(handler: impl FnOnce() -> Result<Vec<u8>, NativeError>) -> i32 {
    match catch_unwind(AssertUnwindSafe(handler)) {
        Ok(Ok(output)) => {
            if output.len() > WASM_MAX_BUFFER_BYTES {
                set_error_envelope(NativeErrorEnvelope {
                    code: NativeErrorCode::TooLarge,
                    message: "PDF tile WASM output exceeds the admission ceiling".to_string(),
                });
                return -1;
            }
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = output);
            0
        }
        Ok(Err(error)) => {
            set_error_envelope(NativeErrorEnvelope::from_error(&error));
            -1
        }
        Err(payload) => {
            SESSION.with(|slot| {
                if let Ok(mut session) = slot.try_borrow_mut() {
                    session.close();
                }
            });
            LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
            set_error_envelope(NativeErrorEnvelope::from_panic(payload));
            ENGINE_FAULT
        }
    }
}

fn set_error_envelope(mut envelope: NativeErrorEnvelope) {
    if envelope.message.len() > MAX_ERROR_MESSAGE_BYTES {
        let mut end = MAX_ERROR_MESSAGE_BYTES;
        while end > 0 && !envelope.message.is_char_boundary(end) {
            end -= 1;
        }
        envelope.message.truncate(end);
    }
    LAST_ERROR.with(|slot| *slot.borrow_mut() = envelope.to_json().into_bytes());
}

#[cfg(test)]
fn clear_last_result() {
    LAST_OUTPUT.with(|slot| *slot.borrow_mut() = Vec::new());
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OP_CLOSE, OP_RENDER, REQUEST_MAGIC, REQUEST_VERSION};

    #[allow(unsafe_code)]
    fn run_frame(frame: &[u8]) -> (i32, Vec<u8>, String) {
        let ptr = evb_pdf_tile_alloc(frame.len());
        assert!(!ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(frame.as_ptr(), ptr, frame.len());
            let status = evb_pdf_tile_run(ptr, frame.len());
            let out_len = evb_pdf_tile_output_len();
            let output = if out_len == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(evb_pdf_tile_output_ptr(), out_len).to_vec()
            };
            let err_len = evb_pdf_tile_error_len();
            let error = if err_len == 0 {
                String::new()
            } else {
                String::from_utf8(slice::from_raw_parts(evb_pdf_tile_error_ptr(), err_len).to_vec())
                    .unwrap()
            };
            evb_pdf_tile_free(ptr, frame.len());
            (status, output, error)
        }
    }

    fn header(op: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity(12);
        buf.extend_from_slice(REQUEST_MAGIC);
        buf.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
        buf.extend_from_slice(&op.to_le_bytes());
        buf
    }

    fn simple_single_page_pdf() -> Vec<u8> {
        let content = b"1 0 0 rg 0 0 10 10 re f";
        let obj1 = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            std::str::from_utf8(content).unwrap()
        );
        let obj2 = "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 10 10] /Resources << >> /Contents 1 0 R >>";
        let obj3 = "<< /Type /Pages /Kids [2 0 R] /Count 1 >>";
        let obj4 = "<< /Type /Catalog /Pages 3 0 R >>";
        let objects = [obj1.as_str(), obj2, obj3, obj4];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes(),
        );
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 4 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len()
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    #[allow(unsafe_code)]
    fn allocator_and_abi_exports_enforce_exact_live_allocation() {
        assert_eq!(
            evb_wasm_request_allocation_abi_version(),
            WASM_REQUEST_ALLOCATION_ABI_VERSION
        );
        assert!(evb_pdf_tile_alloc(0).is_null());
        assert!(evb_pdf_tile_alloc(WASM_MAX_BUFFER_BYTES + 1).is_null());

        let ptr = evb_pdf_tile_alloc(12);
        assert!(!ptr.is_null());
        assert!(evb_pdf_tile_alloc(1).is_null());

        let status = unsafe { evb_pdf_tile_run(ptr, 11) };
        assert_eq!(status, -1);
        let err = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert!(err.contains(r#""code":"invalid-request""#), "got {err}");

        let null_status = unsafe { evb_pdf_tile_run(std::ptr::null(), 12) };
        assert_eq!(null_status, -1);

        unsafe { evb_pdf_tile_free(ptr, 11) };
        assert!(evb_pdf_tile_alloc(1).is_null());
        unsafe { evb_pdf_tile_free(ptr, 12) };

        let next = evb_pdf_tile_alloc(12);
        assert!(!next.is_null());
        unsafe { evb_pdf_tile_free(next, 12) };
    }

    #[test]
    fn wasm_lifecycle_open_render_close_and_reuse() {
        let pdf = simple_single_page_pdf();
        let mut open_req = header(OP_OPEN);
        open_req.extend_from_slice(&pdf);

        let (rc, out, err) = run_frame(&open_req);
        assert_eq!(rc, 0, "err={err}");
        assert!(out.is_empty());
        assert!(err.is_empty());

        let mut render_req = header(OP_RENDER);
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&0u32.to_le_bytes());
        for value in [1.0f64, 0.0, 0.0, -1.0, 0.0, 10.0] {
            render_req.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(render_req.len(), 72);

        let (rc, out, err) = run_frame(&render_req);
        assert_eq!(rc, 0, "err={err}");
        assert_eq!(out.len(), 10 * 10 * 4);
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);

        let close_req = header(OP_CLOSE);
        let (rc, out, err) = run_frame(&close_req);
        assert_eq!(rc, 0, "err={err}");
        assert!(out.is_empty());

        // Rendering after close fails cleanly with invalid-request.
        let (rc, out, err) = run_frame(&render_req);
        assert_eq!(rc, -1);
        assert!(out.is_empty());
        assert!(err.contains(r#""code":"invalid-request""#), "got {err}");
    }

    #[test]
    fn rust_panic_returns_engine_fault_minus_two_and_clears_session() {
        let pdf = simple_single_page_pdf();
        let mut open_req = header(OP_OPEN);
        open_req.extend_from_slice(&pdf);
        let (rc, _, _) = run_frame(&open_req);
        assert_eq!(rc, 0);
        assert!(SESSION.with(|s| s.borrow().is_open()));

        let status = dispatch_checked(|| -> Result<Vec<u8>, NativeError> {
            panic!("synthetic panic for engine fault test");
        });
        assert_eq!(status, ENGINE_FAULT);
        assert_eq!(status, -2);
        assert!(!SESSION.with(|s| s.borrow().is_open()));
        assert_eq!(evb_pdf_tile_output_len(), 0);
        let err = LAST_ERROR.with(|slot| String::from_utf8(slot.borrow().clone()).unwrap());
        assert!(err.contains(r#""code":"panic""#), "got {err}");
        assert!(
            err.contains("synthetic panic for engine fault test"),
            "got {err}"
        );
    }

    #[test]
    fn clearing_output_releases_its_allocation() {
        LAST_OUTPUT.with(|slot| {
            *slot.borrow_mut() = Vec::with_capacity(4096);
        });
        clear_last_result();
        LAST_OUTPUT.with(|slot| {
            assert_eq!(slot.borrow().capacity(), 0);
        });
    }

    #[test]
    fn op_render_reuses_output_buffer_and_op_close_releases_it() {
        let pdf = simple_single_page_pdf();
        let mut open_req = header(OP_OPEN);
        open_req.extend_from_slice(&pdf);
        let (rc, _, err) = run_frame(&open_req);
        assert_eq!(rc, 0, "err={err}");

        let mut render_req = header(OP_RENDER);
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&1u32.to_le_bytes());
        for value in [1.0f64, 0.0, 0.0, -1.0, 0.0, 10.0] {
            render_req.extend_from_slice(&value.to_le_bytes());
        }

        let (rc, out1, err) = run_frame(&render_req);
        assert_eq!(rc, 0, "err={err}");
        let ptr1 = LAST_OUTPUT.with(|slot| slot.borrow().as_ptr());
        let cap1 = LAST_OUTPUT.with(|slot| slot.borrow().capacity());
        assert!(cap1 >= 10 * 10 * 4);

        let (rc, out2, err) = run_frame(&render_req);
        assert_eq!(rc, 0, "err={err}");
        assert_eq!(out1, out2);
        let ptr2 = LAST_OUTPUT.with(|slot| slot.borrow().as_ptr());
        assert_eq!(
            ptr1, ptr2,
            "repeated OP_RENDER should reuse LAST_OUTPUT buffer"
        );

        // OP_CLOSE releases LAST_OUTPUT's allocation.
        let (rc, _, err) = run_frame(&header(OP_CLOSE));
        assert_eq!(rc, 0, "err={err}");
        LAST_OUTPUT.with(|slot| {
            assert_eq!(slot.borrow().capacity(), 0);
        });
    }
    #[test]
    #[allow(unsafe_code)]
    fn op_open_adopts_request_allocation_zero_copy_and_preserves_free_abi() {
        let pdf = simple_single_page_pdf();
        let mut open_req = header(OP_OPEN);
        open_req.extend_from_slice(&pdf);

        let ptr = evb_pdf_tile_alloc(open_req.len());
        assert!(!ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(open_req.as_ptr(), ptr, open_req.len());
            let status = evb_pdf_tile_run(ptr, open_req.len());
            assert_eq!(status, 0);

            // Prove zero-copy adoption: PdfData points directly into `ptr + REQUEST_HEADER_BYTES`.
            let adopted_ptr = SESSION.with(|slot| slot.borrow().open_pdf_data_ptr());
            assert_eq!(
                adopted_ptr,
                Some(ptr.add(REQUEST_HEADER_BYTES).cast_const())
            );

            // Exact free ABI before matching free: alloc stays blocked, re-running adopted ptr fails,
            // and mismatched free arguments are ignored.
            assert!(evb_pdf_tile_alloc(1).is_null());
            assert_eq!(evb_pdf_tile_run(ptr, open_req.len()), -1);
            evb_pdf_tile_free(ptr, open_req.len() - 1);
            evb_pdf_tile_free(ptr.wrapping_add(1), open_req.len());
            assert!(evb_pdf_tile_alloc(1).is_null());

            // Exact free clears the slot without freeing the adopted PDF buffer.
            evb_pdf_tile_free(ptr, open_req.len());
        }

        // Subsequent OP_RENDER allocates a fresh request buffer and reads the adopted PDF intact.
        let mut render_req = header(OP_RENDER);
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&10u32.to_le_bytes());
        render_req.extend_from_slice(&0u32.to_le_bytes());
        for value in [1.0f64, 0.0, 0.0, -1.0, 0.0, 10.0] {
            render_req.extend_from_slice(&value.to_le_bytes());
        }
        let (rc, out, err) = run_frame(&render_req);
        assert_eq!(rc, 0, "err={err}");
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);

        // Failed OP_OPEN clears prior slice first and keeps its request valid until free.
        let mut bad_open = header(OP_OPEN);
        bad_open.extend_from_slice(b"not a pdf");
        let bad_ptr = evb_pdf_tile_alloc(bad_open.len());
        assert!(!bad_ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(bad_open.as_ptr(), bad_ptr, bad_open.len());
            let status = evb_pdf_tile_run(bad_ptr, bad_open.len());
            assert_eq!(status, -1);
            assert!(!SESSION.with(|slot| slot.borrow().is_open()));
            assert!(evb_pdf_tile_alloc(1).is_null());
            evb_pdf_tile_free(bad_ptr, bad_open.len());
        }

        // Allocator is free again after matching free on failed OP_OPEN.
        let next = evb_pdf_tile_alloc(12);
        assert!(!next.is_null());
        unsafe { evb_pdf_tile_free(next, 12) };

        // Replacing one adopted open slice with another releases the old buffer and adopts the new one.
        let ptr1 = evb_pdf_tile_alloc(open_req.len());
        assert!(!ptr1.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(open_req.as_ptr(), ptr1, open_req.len());
            assert_eq!(evb_pdf_tile_run(ptr1, open_req.len()), 0);
            evb_pdf_tile_free(ptr1, open_req.len());
        }
        let ptr2 = evb_pdf_tile_alloc(open_req.len());
        assert!(!ptr2.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(open_req.as_ptr(), ptr2, open_req.len());
            assert_eq!(evb_pdf_tile_run(ptr2, open_req.len()), 0);
            assert_eq!(
                SESSION.with(|slot| slot.borrow().open_pdf_data_ptr()),
                Some(ptr2.add(REQUEST_HEADER_BYTES).cast_const())
            );
            evb_pdf_tile_free(ptr2, open_req.len());
        }
        let (rc, _, err) = run_frame(&header(OP_CLOSE));
        assert_eq!(rc, 0, "err={err}");
        assert!(!SESSION.with(|slot| slot.borrow().is_open()));
    }
}
