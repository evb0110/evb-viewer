pub mod allocator;
pub mod batch;
pub mod job;
pub mod output;

pub use evb_pdf_wasm_support::{
    bounded_io, pdf_catalog, wasm_request_allocation, NativeError, NativeErrorCode,
    NativeErrorEnvelope,
};

/// Ceiling on the CPU threads one native tool may run at once.
pub const MAX_WORKER_THREADS: usize = 16;
