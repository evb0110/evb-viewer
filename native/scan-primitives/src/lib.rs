//! Deterministic image and geometry primitives for scanned-page cleanup.

pub mod background;
pub mod binary;
pub mod blur;
pub mod components;
pub mod distance;
pub mod geometry;
pub mod gray;
pub mod morphology;
pub mod parallel;
pub mod rgb;
pub mod source_raster;
pub mod threshold;
#[cfg(all(
    feature = "wasm-simd-oracle",
    target_arch = "wasm32",
    target_os = "unknown"
))]
mod wasm_simd_oracle;

pub use binary::BinaryImage;
pub use components::{Component, ComponentMap, ComponentRuns};
pub use geometry::{Affine, Line, Point, Polygon, Projective, Rect};
pub use gray::{GrayImage, GrayView};
pub use rgb::RgbImage;
