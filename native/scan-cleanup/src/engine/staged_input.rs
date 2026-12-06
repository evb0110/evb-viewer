#[cfg(test)]
use crate::io::raster;
use evb_native_support::{NativeError, NativeErrorCode};
#[cfg(test)]
use std::path::Path;

pub(crate) fn invalid(message: impl Into<String>) -> NativeError {
    NativeError::new(NativeErrorCode::InvalidRequest, message.into())
}

#[cfg(test)]
pub(crate) fn map_raster_error(
    error: raster::RasterReadError,
    path: &Path,
    page_index: usize,
) -> NativeError {
    NativeError::new(
        match error {
            raster::RasterReadError::Io(_) => NativeErrorCode::Io,
            raster::RasterReadError::Invalid(_) => NativeErrorCode::InvalidRequest,
            raster::RasterReadError::TooLarge(_) => NativeErrorCode::TooLarge,
        },
        format!(
            "Unable to read scan-cleanup raster for page {} ({}): {error}",
            page_index + 1,
            path.display(),
        ),
    )
}
