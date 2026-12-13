pub mod catalog;
pub mod content_parse;
pub mod decrypt;
pub mod font_metrics;
pub mod load_policy;
pub mod outline;
pub mod page_geometry;
pub mod page_locator;
pub mod pdf_source;
pub mod pdf_writer;
pub mod reader_runner;
pub mod standard_type1_metrics;
pub mod terminal_xref;
pub mod types;
pub mod viewer_text;

#[cfg(test)]
mod reader_tests;
#[cfg(any(test, feature = "wasm"))]
mod wasm;

pub use types::Result;
