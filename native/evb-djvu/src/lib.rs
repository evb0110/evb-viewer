//! DjVu document access for the viewer and native document jobs.
#[cfg(any(not(target_arch = "wasm32"), feature = "conversion"))]
mod conversion;
#[cfg(any(not(target_arch = "wasm32"), feature = "conversion"))]
pub use conversion::{
    convert, convert_job, convert_part, convert_to_file, convert_with_resolver, ConversionOptions,
    ConversionResult, DrawText, DrawnFont, DrawnText, PdfStrategy, SourceLine, SourceText,
    SourceWord,
};
mod index;
mod render;
mod tiles;
mod viewer;
#[cfg(all(target_arch = "wasm32", feature = "viewer-wasm"))]
mod wasm;

pub use djvu_rs::{DjVuBookmark, DjVuPage};
pub use index::{validate_outline, Document, File};
pub use render::{
    dimensions, render, render_cancellable, Mode, PixelFormat, Raster, Rectangle, RenderOptions,
};
pub use tiles::{Tile, TileCache, TileKey};
pub use viewer::{page_has_text, page_info, page_text, PageInfo, PageText, Session, TextZoneInfo};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("DjVu operation cancelled")]
    Cancelled,
    #[error("DjVu PDF exceeds the output size limit")]
    OutputTooLarge,
    #[error(transparent)]
    Io(std::io::Error),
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
