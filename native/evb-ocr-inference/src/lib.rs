// Modified by EVB Viewer for in-memory page inference. See ../README.md.
//! EVB page inference fork. See NOTICE and ../README.md.
pub mod engine;
pub mod error;
pub mod multilang;
pub mod params;
pub mod result;

// Internals are private, so the compiler reports whatever nothing uses. The names other crates need
// are exported below.
mod act;
mod beam;
mod cxxsort;
mod decode;
mod dict;
mod forward;
mod gemm;
mod image;
mod layout;
mod model;
mod netinput;
mod page;
mod preprocess;
mod reader;
mod trie;
mod unichar;

mod gemm_neon;
mod tables;

pub use dict::{DawgType, SYSTEM_DAWG_PERM, SquishedDawg};
pub use engine::{Engine, LineOutput, LinePart, Options, Session};
pub use error::{Error, Result};
pub use image::ImageRef;
pub use model::{
    Layer, NT, TESSDATA_LSTM_UNICHARSET, Unicharset, Weights, read_network, split_traineddata,
};
pub use netinput::{Pix, Rgb};
pub use page::api::{PageOptions, recognize_page_multi};
pub use page::thresh::ThresholdMethod;
pub use preprocess::Gray;
pub use reader::Reader;
