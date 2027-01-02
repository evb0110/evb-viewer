//! Single memory-budget rule shared across desktop and native operations
//! (loading, grouping, annotation writes, OCR, images, and print).
//!
//! One operation is budgeted a quarter of the effective available RAM, with no
//! fixed per-format megapixel or megabyte ceiling.

/// Default effective RAM in MiB when the host cannot report available memory.
pub const DEFAULT_MEMORY_MB: usize = 2048;

/// Working-set bytes budgeted for one operation from effective available RAM in MiB.
pub fn operation_bytes(memory_mb: Option<usize>) -> u64 {
    let mb = memory_mb.unwrap_or(DEFAULT_MEMORY_MB) as u64;
    mb.saturating_mul(1 << 20) / 4
}
