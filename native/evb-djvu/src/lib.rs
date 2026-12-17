//! DjVu document access for the viewer and native document jobs.
mod index;
mod render;
mod viewer;
#[cfg(all(target_arch = "wasm32", feature = "viewer-wasm"))]
mod wasm;

pub use djvu_rs::{DjVuBookmark, DjVuPage};
pub use index::{Document, File};
pub use render::{render, Mode, PixelFormat, Raster, Rectangle, RenderOptions};
pub use viewer::Session;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Missing DjVu component: {0}")]
    Missing(String),
    #[error(transparent)]
    Document(#[from] djvu_rs::DocError),
    #[error(transparent)]
    Container(#[from] djvu_rs::IffError),
    #[error(transparent)]
    Compression(#[from] djvu_rs::BzzError),
    #[error(transparent)]
    Render(#[from] djvu_rs::djvu_render::RenderError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
