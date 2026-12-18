// Modified by EVB Viewer for in-memory page inference. See ../README.md.
//! EVB page inference fork. See NOTICE and ../README.md.
pub mod engine;
pub mod error;
pub mod multilang;
pub mod params;
pub mod result;

// Internals: public so that tools, tests and experiments can reach them, but not part of the supported
// API. They may change in any release.
#[doc(hidden)]
pub mod act;
#[doc(hidden)]
pub mod beam;
#[doc(hidden)]
pub mod cxxsort;
#[doc(hidden)]
pub mod decode;
#[doc(hidden)]
pub mod dict;
#[doc(hidden)]
pub mod forward;
#[doc(hidden)]
pub mod gemm;
#[doc(hidden)]
pub mod image;
#[doc(hidden)]
pub mod layout;
#[doc(hidden)]
pub mod model;
#[doc(hidden)]
pub mod netinput;
#[doc(hidden)]
pub mod osd;
#[doc(hidden)]
pub mod page;

#[doc(hidden)]
pub mod preprocess;
#[doc(hidden)]
pub mod reader;
#[doc(hidden)]
pub mod trie;
#[doc(hidden)]
pub mod unichar;

mod gemm_neon;
mod simd;
mod tables;

pub use engine::{Engine, LineOutput, LinePart, Options, Session};
pub use error::{Error, Result};
pub use image::ImageRef;
pub use netinput::{Pix, Rgb};
pub use page::api::PageOptions;
pub use preprocess::Gray;
