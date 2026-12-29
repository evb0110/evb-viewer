//! Scan cleanup (M21, section 11.2): the reader's choices, the engine's detection and previews, and
//! the review that ties them to one document's bytes. The engine's `scan-detect` and `scan-convert`
//! jobs own every policy that touches pixels; nothing here changes an engine input, threshold,
//! model or tonal rule.
pub mod completed;
pub mod findings;
pub mod job;
pub mod output;
pub mod preferences;
#[cfg(test)]
pub(crate) mod process_tests;
pub mod review;
pub mod settings;
