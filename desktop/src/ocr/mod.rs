//! OCR (M20, section 11.1): the language registry, model delivery and what the dialog chooses.
//! Recognition itself is the engine's `ocr` job; this module never changes its input pixels,
//! models, language order or decoding settings.
pub mod catalog;
pub mod chooser;
pub mod docx;
pub mod export;
pub mod layout;
pub mod models;
#[cfg(test)]
mod process_tests;
pub mod registry;
pub mod review;
pub mod run;
pub mod session;
