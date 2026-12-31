pub mod allocator;
pub mod batch;
pub mod job;
pub mod output;

pub use evb_pdf_wasm_support::{
    bounded_io, jpeg::color_transform as jpeg_color_transform, pdf_catalog,
    wasm_request_allocation, NativeError, NativeErrorCode, NativeErrorEnvelope, MAX_DIRECT_PIXELS,
};

/// `error` naming source page `number`, with its code kept. An error that
/// already names the page is only made `Send`.
pub fn page_error(number: usize, error: Box<dyn std::error::Error>) -> NativeError {
    let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    let page = format!("page {number}");
    let named = message
        .to_lowercase()
        .split(&page)
        .skip(1)
        .any(|rest| !rest.starts_with(|next: char| next.is_ascii_digit()));
    NativeError::new(
        code,
        if named {
            message
        } else {
            format!("Page {number}: {message}")
        },
    )
}

/// Ceiling on the CPU threads one native tool may run at once.
pub const MAX_WORKER_THREADS: usize = 16;
