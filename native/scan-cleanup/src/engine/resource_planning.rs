//! Per-request analysis-stage cache.
use crate::cache::{ByteLru, DEFAULT_CACHE_BUDGET_BYTES};
use std::sync::{Arc, Mutex};

pub(crate) fn request_cache() -> Arc<Mutex<ByteLru>> {
    Arc::new(Mutex::new(ByteLru::new(DEFAULT_CACHE_BUDGET_BYTES / 2)))
}
