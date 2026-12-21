// CI timing probe: scan-cleanup PR (1/3)
pub mod auto_dewarp;
pub mod background;
pub mod bw;
#[doc(hidden)]
pub mod calibration;
mod clock;
mod coherent_edges;
pub mod content;
pub mod deskew;
pub mod dewarp;
pub mod domain;
mod edge_artifacts;
pub mod engine;
mod faint_core;
pub mod ink_consistency;
pub mod io;
pub mod mode_select;
mod mrc;
pub mod ocr;
pub(crate) mod perception;
pub mod picture;
pub mod print_landmarks;
pub mod protocol;
pub mod split;
pub mod text_tone;
mod thin_strokes;
pub mod tonal_evidence;

pub use domain::options::*;
pub mod job;
