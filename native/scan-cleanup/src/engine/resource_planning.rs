//! Per-request analysis-stage cache.
use crate::cache::{ByteLru, DEFAULT_CACHE_BUDGET_BYTES};
use std::sync::{Arc, Mutex};

pub(crate) fn request_cache() -> Arc<Mutex<ByteLru>> {
    Arc::new(Mutex::new(ByteLru::new(DEFAULT_CACHE_BUDGET_BYTES / 2)))
}

#[cfg(test)]
use crate::cache::{PageCache, SourceFingerprint};
#[cfg(test)]
use evb_native_support::NativeError;

#[cfg(test)]
pub(crate) fn page_cache_for(
    page: &crate::protocol::manifest_v3::Page,
    shared: &Arc<Mutex<ByteLru>>,
) -> Result<PageCache, NativeError> {
    let source = SourceFingerprint::from_path(&page.input_path, page.source_page_index).map_err(
        |error| {
            NativeError::new(
                evb_native_support::NativeErrorCode::Io,
                format!(
                    "Unable to read scan-cleanup input for page {} ({}): {error}",
                    page.source_page_index + 1,
                    page.input_path.display(),
                ),
            )
        },
    )?;
    Ok(PageCache::new(Arc::clone(shared), source))
}
