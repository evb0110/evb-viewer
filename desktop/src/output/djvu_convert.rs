//! DjVu-to-PDF conversion metadata, policy, and lazy background size estimation,
//! matching Stable (`djvuConversionPolicy.ts`, `djvuConvertDialogPresets.ts`,
//! `electron/features/djvu/main/metadata.ts`, and `electron/features/djvu/main/estimateSizes.ts`).
use super::{Conversion, Source, process, run_job, snapshot};
use crate::{djvu, engine::Error, jobs::Stop};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

/// Effective-pixel cap for DjVu direct-raster PDF conversion, matching Stable
/// `DJVU_PDF_DIRECT_CONVERSION_EFFECTIVE_PIXEL_LIMIT` (`djvuConversionPolicy.ts`).
pub const DIRECT_EFFECTIVE_PIXEL_LIMIT: u128 = 8_000_000_000;
const FALLBACK_PAGE_AREA_SQ_IN: f64 = 8.5 * 11.0;
pub const DEFAULT_SOURCE_DPI: u32 = 300;
/// Maximum sample-page pixels per estimator probe (`DJVU_ESTIMATE_MAX_SAMPLE_PIXELS`).
const ESTIMATE_MAX_SAMPLE_PIXELS: f64 = 12_000_000.0;
const ESTIMATE_CACHE_MAX_ENTRIES: usize = 64;
const ESTIMATE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

pub const PRESET_SUBSAMPLES: [u32; 3] = [1, 2, 4];

/// Per-page upright dimensions and DPI reported by `djvu-read` (`page-sizes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMetric {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub dpi: u32,
}

/// Snapshot of DjVu metadata loaded asynchronously when the Convert dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DjvuConvertInfo {
    pub page_count: u32,
    pub source_dpi: u32,
    pub has_bookmarks: bool,
    pub page_sizes: Option<Vec<PageMetric>>,
}

/// Aggregated source pixels and minimum allowed direct subsample for one metrics snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceEstimate {
    pub source_pixels: u128,
    pub recommended_subsample: u32,
}

/// Policy decision for one direct-raster subsample (`evaluateDjvuPdfConversionPolicy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyDecision {
    pub subsample: u32,
    pub recommended_subsample: u32,
    pub effective_pixels: u128,
    pub is_allowed: bool,
}

/// Estimated output size for one direct-raster preset (`IDjvuSizeEstimate`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeEstimate {
    pub subsample: u32,
    pub resulting_dpi: u32,
    /// Estimated total bytes for the full document (`page_count`).
    pub estimated_bytes: u64,
    /// Per-page scaled sample bytes so a page-range subset can rescale without re-probing.
    pub bytes_per_page: f64,
}

impl SizeEstimate {
    /// Scales the cached sample estimate to `selected_pages` (matching `estimated_bytes`
    /// when `selected_pages == total_pages`).
    pub fn bytes_for_pages(self, selected_pages: u32, total_pages: u32) -> u64 {
        if self.estimated_bytes == 0 || selected_pages == 0 {
            return 0;
        }
        if selected_pages == total_pages {
            return self.estimated_bytes;
        }
        (self.bytes_per_page * f64::from(selected_pages)).round() as u64
    }
}

pub fn normalize_subsample(subsample: u32) -> u32 {
    subsample.max(1)
}

pub fn resulting_dpi(source_dpi: u32, subsample: u32) -> u32 {
    let dpi = if source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        source_dpi
    };
    let s = normalize_subsample(subsample);
    ((f64::from(dpi) / f64::from(s)).round() as u32).max(1)
}

/// Computes total source pixels for the full document or a 1-based `selected_pages` subset.
pub fn source_pixels(
    page_count: u32,
    source_dpi: u32,
    page_sizes: Option<&[PageMetric]>,
    selected_pages: Option<&[u32]>,
) -> u128 {
    let effective_count = selected_pages
        .filter(|pages| !pages.is_empty())
        .map_or(page_count, |pages| pages.len() as u32)
        .max(1);
    if let Some(sizes) = page_sizes {
        let sum: u128 = match selected_pages.filter(|pages| !pages.is_empty()) {
            Some(pages) => pages
                .iter()
                .filter_map(|&p| p.checked_sub(1).and_then(|idx| sizes.get(idx as usize)))
                .filter(|m| m.width > 0 && m.height > 0)
                .map(|m| u128::from(m.width).saturating_mul(u128::from(m.height)))
                .sum(),
            None => sizes
                .iter()
                .filter(|m| m.width > 0 && m.height > 0)
                .map(|m| u128::from(m.width).saturating_mul(u128::from(m.height)))
                .sum(),
        };
        if sum > 0 {
            return sum;
        }
    }
    let count = f64::from(effective_count);
    let dpi = f64::from(if source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        source_dpi
    });
    (count * dpi * dpi * FALLBACK_PAGE_AREA_SQ_IN).round() as u128
}

pub fn effective_pixels(total_source_pixels: u128, subsample: u32) -> u128 {
    let s = u128::from(normalize_subsample(subsample));
    total_source_pixels.div_ceil(s * s)
}

/// Aggregates source pixels and the smallest allowed direct subsample (`estimateDjvuPdfConversionSource`).
pub fn estimate_source(
    page_count: u32,
    source_dpi: u32,
    page_sizes: Option<&[PageMetric]>,
    selected_pages: Option<&[u32]>,
) -> SourceEstimate {
    let pixels = source_pixels(page_count, source_dpi, page_sizes, selected_pages);
    let recommended_subsample = PRESET_SUBSAMPLES
        .into_iter()
        .find(|&s| effective_pixels(pixels, s) <= DIRECT_EFFECTIVE_PIXEL_LIMIT)
        .unwrap_or(*PRESET_SUBSAMPLES.last().unwrap());
    SourceEstimate {
        source_pixels: pixels,
        recommended_subsample,
    }
}

/// Evaluates whether a direct-raster subsample is permitted (`evaluateDjvuPdfConversionPolicy`).
pub fn evaluate_policy(source: SourceEstimate, subsample: u32) -> PolicyDecision {
    let normalized = normalize_subsample(subsample);
    let eff = effective_pixels(source.source_pixels, normalized);
    PolicyDecision {
        subsample: normalized,
        recommended_subsample: source.recommended_subsample,
        effective_pixels: eff,
        is_allowed: normalized >= source.recommended_subsample
            || eff <= DIRECT_EFFECTIVE_PIXEL_LIMIT,
    }
}

/// Whether `preset` is allowed under `source`. Compact presets are always allowed.
pub fn preset_allowed(source: SourceEstimate, preset: Conversion) -> bool {
    preset.is_compact() || evaluate_policy(source, preset.subsample()).is_allowed
}

/// Recommended direct-raster subsample matching Stable `resolveRecommendedAdvancedDirectPresetValue`:
/// combines page-count defaults (`>= 700 -> 4`, `>= 250 -> 2`, else `1`) with the pixel-cap minimum.
pub fn recommended_direct_subsample(page_count: u32, source: SourceEstimate) -> u32 {
    let page_default = if page_count >= 700 {
        4
    } else if page_count >= 250 {
        2
    } else {
        1
    };
    page_default.max(source.recommended_subsample)
}

/// Picks the middle-third sample page matching Stable `estimateSizes.ts`.
pub fn sample_page_number(page_count: u32) -> u32 {
    let count = page_count.max(1);
    let third = (f64::from(count) * 0.33).floor() as u32;
    third.clamp(1, count)
}

/// Bounds a single sample probe by `ESTIMATE_MAX_SAMPLE_PIXELS` even on oversized scans.
pub fn bounded_sample_subsample(preset_subsample: u32, width: u32, height: u32) -> u32 {
    let preset = normalize_subsample(preset_subsample);
    let pixels = f64::from(width) * f64::from(height);
    if !pixels.is_finite() || pixels <= 0.0 {
        return preset;
    }
    let min_for_budget = (pixels / ESTIMATE_MAX_SAMPLE_PIXELS).sqrt().ceil() as u32;
    preset.max(min_for_budget.max(1))
}

/// Scales one measured sample PDF size to per-page and full-document byte estimates.
pub fn scale_sample_estimate(
    sample_bytes: u64,
    page_count: u32,
    sample_subsample: u32,
    preset_subsample: u32,
) -> (u64, f64) {
    let ratio = f64::from(normalize_subsample(sample_subsample))
        / f64::from(normalize_subsample(preset_subsample));
    let per_page = (sample_bytes as f64) * ratio * ratio;
    let total = (per_page * f64::from(page_count.max(1))).round() as u64;
    (total, per_page)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocInfoValue {
    page_count: u32,
    #[serde(default)]
    has_outline: bool,
    #[serde(default)]
    source_dpi: u32,
}

fn djvu_read_job(task: Value, components: &[String]) -> Value {
    let mut job = json!({
        "kind": "djvu-read",
        "options": { "task": task }
    });
    if !components.is_empty() {
        job["options"]["components"] = json!(components);
    }
    job
}

pub(crate) fn parse_doc_info(report: &Value) -> Result<(u32, u32, bool), Error> {
    let info: DocInfoValue = serde_json::from_value(report["value"].clone())
        .map_err(|err| Error::new("protocol", format!("Invalid DjVu doc-info reply: {err}")))?;
    if info.page_count == 0 {
        return Err(Error::new("djvu", "Invalid DjVu page count: 0"));
    }
    let dpi = if info.source_dpi == 0 {
        DEFAULT_SOURCE_DPI
    } else {
        info.source_dpi
    };
    Ok((info.page_count, dpi, info.has_outline))
}

pub(crate) fn parse_page_sizes(report: &Value) -> Option<Vec<PageMetric>> {
    let sizes: Vec<PageMetric> = serde_json::from_value(report["value"].clone()).ok()?;
    (!sizes.is_empty()).then_some(sizes)
}

pub(crate) fn has_readable_bookmarks(report: &Value, page_count: u32) -> bool {
    djvu::normalize_outline(&report["value"], Some(page_count))
        .map(|items| !items.is_empty())
        .unwrap_or(false)
}

/// Loads DjVu conversion metadata (`doc-info`, optional `outline`, best-effort `page-sizes`)
/// from a frozen snapshot of `source`. Cancels promptly when `stop` is triggered.
pub fn load_info(source: &Source, stop: &Stop) -> Result<DjvuConvertInfo, Error> {
    if source.components.is_none() {
        return Err(Error::new("djvu", "Not a DjVu document"));
    }
    let snap = source.snapshot(stop)?;
    let display_name = source.display_name();
    let (_, doc_info_report) = process(
        source.owner,
        snap.inputs.clone(),
        djvu_read_job(json!({"op": "doc-info"}), &snap.components),
        display_name.clone(),
        stop,
        &mut |_, _| {},
    )?;
    let (page_count, source_dpi, has_outline) = parse_doc_info(&doc_info_report)?;

    snapshot::check(stop)?;
    let has_bookmarks = if has_outline {
        match process(
            source.owner,
            snap.inputs.clone(),
            djvu_read_job(json!({"op": "outline"}), &snap.components),
            display_name.clone(),
            stop,
            &mut |_, _| {},
        ) {
            Ok((_, outline_report)) => has_readable_bookmarks(&outline_report, page_count),
            Err(_) if stop.stopped() => {
                return Err(Error::new("cancelled", "DjVu info load stopped"));
            }
            Err(_) => false,
        }
    } else {
        false
    };

    snapshot::check(stop)?;
    let page_sizes = match process(
        source.owner,
        snap.inputs.clone(),
        djvu_read_job(json!({"op": "page-sizes"}), &snap.components),
        display_name,
        stop,
        &mut |_, _| {},
    ) {
        Ok((_, sizes_report)) => parse_page_sizes(&sizes_report),
        Err(_) if stop.stopped() => {
            return Err(Error::new("cancelled", "DjVu info load stopped"));
        }
        Err(_) => None,
    };

    Ok(DjvuConvertInfo {
        page_count,
        source_dpi,
        has_bookmarks,
        page_sizes,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EstimateKey {
    path: PathBuf,
    revision: String,
    page_count: u32,
    components: Vec<(String, PathBuf, String)>,
}

impl EstimateKey {
    fn from_source(source: &Source, page_count: u32) -> Self {
        let components = source
            .components
            .as_deref()
            .map(|items| {
                items
                    .iter()
                    .map(|(component, fact)| {
                        (component.name.clone(), component.path.clone(), fact.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            path: source.grant.path.clone(),
            revision: source.grant.fact(),
            page_count,
            components,
        }
    }
}

#[derive(Clone)]
struct CacheEntry {
    estimates: Vec<SizeEstimate>,
    cached_at: Instant,
    accessed_at: Instant,
}

struct InFlightState {
    result: Option<Result<Vec<SizeEstimate>, Error>>,
    waiters: usize,
    stopping: bool,
    stop: Stop,
}

struct InFlightEntry {
    state: Mutex<InFlightState>,
    ready: Condvar,
    #[cfg(test)]
    waiters_changed: Condvar,
}

#[derive(Default)]
struct EstimateStore {
    cache: HashMap<EstimateKey, CacheEntry>,
    in_flight: HashMap<EstimateKey, Arc<InFlightEntry>>,
}

impl EstimateStore {
    fn prune(&mut self, now: Instant) {
        self.cache.retain(|_, entry| {
            now.saturating_duration_since(entry.cached_at) <= ESTIMATE_CACHE_TTL
        });
        while self.cache.len() > ESTIMATE_CACHE_MAX_ENTRIES {
            let Some(oldest_key) = self
                .cache
                .iter()
                .min_by_key(|(_, entry)| entry.accessed_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.cache.remove(&oldest_key);
        }
    }

    fn leave_in_flight(store_mutex: &Mutex<Self>, key: &EstimateKey, entry: &Arc<InFlightEntry>) {
        let mut guard = store_mutex.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.waiters = state.waiters.saturating_sub(1);
        #[cfg(test)]
        entry.waiters_changed.notify_all();
        if state.waiters == 0 && state.result.is_none() {
            state.stopping = true;
            state.stop.stop();
            if guard
                .in_flight
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, entry))
            {
                guard.in_flight.remove(key);
            }
        }
    }

    fn get_or_compute<F>(
        store_mutex: &Arc<Mutex<Self>>,
        key: EstimateKey,
        stop: &Stop,
        now: Instant,
        compute: F,
    ) -> Result<Vec<SizeEstimate>, Error>
    where
        F: FnOnce(&Stop) -> Result<Vec<SizeEstimate>, Error>,
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        if stop.stopped() {
            return Err(Error::new("cancelled", "DjVu estimate cancelled"));
        }
        enum Admission {
            Hit(Vec<SizeEstimate>),
            Join(Arc<InFlightEntry>),
            Lead(Arc<InFlightEntry>),
        }
        let admission = {
            let mut guard = store_mutex.lock().unwrap_or_else(PoisonError::into_inner);
            guard.prune(now);
            if let Some(entry) = guard.cache.get_mut(&key) {
                entry.accessed_at = now;
                Admission::Hit(entry.estimates.clone())
            } else {
                let joinable = guard.in_flight.get(&key).cloned().and_then(|in_flight| {
                    let mut state = in_flight
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if !state.stopping && state.result.is_none() {
                        state.waiters += 1;
                        #[cfg(test)]
                        in_flight.waiters_changed.notify_all();
                        Some(in_flight.clone())
                    } else {
                        None
                    }
                });
                if let Some(in_flight) = joinable {
                    Admission::Join(in_flight)
                } else {
                    let entry = Arc::new(InFlightEntry {
                        state: Mutex::new(InFlightState {
                            result: None,
                            waiters: 1,
                            stopping: false,
                            stop: Stop::default(),
                        }),
                        ready: Condvar::new(),
                        #[cfg(test)]
                        waiters_changed: Condvar::new(),
                    });
                    guard.in_flight.insert(key.clone(), entry.clone());
                    Admission::Lead(entry)
                }
            }
        };

        let entry = match admission {
            Admission::Hit(estimates) => return Ok(estimates),
            Admission::Join(in_flight) => {
                return Self::wait_in_flight(store_mutex, &key, in_flight, stop);
            }
            Admission::Lead(entry) => entry,
        };
        let shared_stop = {
            let state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.stop.clone()
        };

        // Link this caller's stop to the shared stop only when no other waiter remains,
        // and detach the stopping entry under the store lock so fresh callers never join it.
        let caller_stop = stop.clone();
        let watcher_store = store_mutex.clone();
        let watcher_key = key.clone();
        let watcher_entry = entry.clone();
        let leader_left = Arc::new(AtomicBool::new(false));
        let watcher_left = leader_left.clone();
        let watcher_done = Arc::new((Mutex::new(false), Condvar::new()));
        let watcher_done_bg = watcher_done.clone();
        let watcher = std::thread::Builder::new()
            .name("djvu-estimate-cancel".into())
            .spawn(move || {
                let (done_lock, done_cv) = &*watcher_done_bg;
                let mut done = done_lock.lock().unwrap_or_else(PoisonError::into_inner);
                while !*done {
                    if caller_stop.stopped() {
                        drop(done);
                        if watcher_left
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            Self::leave_in_flight(&watcher_store, &watcher_key, &watcher_entry);
                        }
                        return;
                    }
                    let (next, _) = done_cv
                        .wait_timeout(done, Duration::from_millis(25))
                        .unwrap_or_else(PoisonError::into_inner);
                    done = next;
                }
            });

        let result = compute(&shared_stop);
        {
            let (done_lock, done_cv) = &*watcher_done;
            *done_lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
            done_cv.notify_all();
        }
        if let Ok(handle) = watcher {
            let _ = handle.join();
        }

        {
            let mut guard = store_mutex.lock().unwrap_or_else(PoisonError::into_inner);
            let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
            let is_current = guard
                .in_flight
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &entry));
            if is_current && !state.stopping {
                if let Ok(ref estimates) = result {
                    let finished_at = Instant::now().max(now);
                    guard.cache.insert(
                        key.clone(),
                        CacheEntry {
                            estimates: estimates.clone(),
                            cached_at: finished_at,
                            accessed_at: finished_at,
                        },
                    );
                    guard.prune(finished_at);
                }
                guard.in_flight.remove(&key);
            }
            state.result = Some(result.clone());
            if !leader_left.swap(true, Ordering::SeqCst) {
                state.waiters = state.waiters.saturating_sub(1);
            }
            entry.ready.notify_all();
        }
        if stop.stopped() {
            return Err(Error::new("cancelled", "DjVu estimate cancelled"));
        }
        result
    }

    #[cfg(test)]
    fn wait_for_waiters(
        store_mutex: &Mutex<Self>,
        key: &EstimateKey,
        target: usize,
        timeout: Duration,
    ) -> bool {
        let entry = store_mutex
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .in_flight
            .get(key)
            .cloned();
        let Some(entry) = entry else {
            return target == 0;
        };
        let state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, _) = entry
            .waiters_changed
            .wait_timeout_while(state, timeout, |s| s.waiters != target)
            .unwrap_or_else(PoisonError::into_inner);
        state.waiters == target
    }

    fn wait_in_flight(
        store_mutex: &Mutex<Self>,
        key: &EstimateKey,
        entry: Arc<InFlightEntry>,
        stop: &Stop,
    ) -> Result<Vec<SizeEstimate>, Error> {
        let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(result) = state.result.clone() {
                state.waiters = state.waiters.saturating_sub(1);
                return if stop.stopped() {
                    Err(Error::new("cancelled", "DjVu estimate cancelled"))
                } else {
                    result
                };
            }
            if stop.stopped() {
                drop(state);
                Self::leave_in_flight(store_mutex, key, &entry);
                return Err(Error::new("cancelled", "DjVu estimate cancelled"));
            }
            let (next_state, _) = entry
                .ready
                .wait_timeout(state, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner);
            state = next_state;
        }
    }
}

fn global_store() -> &'static Arc<Mutex<EstimateStore>> {
    static STORE: OnceLock<Arc<Mutex<EstimateStore>>> = OnceLock::new();
    STORE.get_or_init(|| Arc::new(Mutex::new(EstimateStore::default())))
}

/// Lazily estimates direct-raster PDF sizes for subsamples `[1, 2, 4]`,
/// sharing a TTL/LRU cache and in-flight deduplication across dialogs.
pub fn estimate_sizes(
    source: &Source,
    info: &DjvuConvertInfo,
    stop: &Stop,
) -> Result<Vec<SizeEstimate>, Error> {
    if source.components.is_none() {
        return Err(Error::new("djvu", "Not a DjVu document"));
    }
    let page_count = info.page_count.max(1);
    let key = EstimateKey::from_source(source, page_count);
    EstimateStore::get_or_compute(global_store(), key, stop, Instant::now(), |shared_stop| {
        compute_estimates(source, info, shared_stop)
    })
}

fn compute_estimates(
    source: &Source,
    info: &DjvuConvertInfo,
    stop: &Stop,
) -> Result<Vec<SizeEstimate>, Error> {
    snapshot::check(stop)?;
    let page_count = info.page_count.max(1);
    let sample_page = sample_page_number(page_count);
    let snap = source.snapshot(stop)?;
    let display_name = source.display_name();

    let (sample_w, sample_h) = info
        .page_sizes
        .as_deref()
        .and_then(|sizes| sizes.get((sample_page - 1) as usize))
        .map(|m| (m.width, m.height))
        .unwrap_or_else(|| {
            // Fall back to probing just the sample page if page_sizes was unavailable.
            let probe = process(
                source.owner,
                snap.inputs.clone(),
                djvu_read_job(
                    json!({"op": "page-info", "pageNumber": sample_page}),
                    &snap.components,
                ),
                display_name.clone(),
                stop,
                &mut |_, _| {},
            );
            probe
                .ok()
                .and_then(|(_, report)| {
                    let w = report["value"]["width"].as_u64()? as u32;
                    let h = report["value"]["height"].as_u64()? as u32;
                    Some((w, h))
                })
                .unwrap_or((0, 0))
        });

    let mut estimates = Vec::with_capacity(PRESET_SUBSAMPLES.len());
    for preset_subsample in PRESET_SUBSAMPLES {
        snapshot::check(stop)?;
        let sample_subsample = bounded_sample_subsample(preset_subsample, sample_w, sample_h);
        let mut job = json!({
            "kind": "djvu-to-pdf",
            "options": {
                "pdfStrategy": "direct",
                "subsample": sample_subsample,
                "pageNumbers": [sample_page],
                "preserveBookmarks": false,
                "reportSourceText": false,
                "maxOutputBytes": i32::MAX,
                "resumable": false
            }
        });
        if !snap.components.is_empty() {
            job["options"]["components"] = json!(snap.components);
        }
        let (estimated_bytes, bytes_per_page) = match run_job(
            source.owner,
            snap.inputs.clone(),
            job,
            display_name.clone(),
            stop,
            &mut |_, _| {},
        ) {
            Ok((output, _)) => match fs::metadata(&output.path) {
                Ok(meta) => scale_sample_estimate(
                    meta.len(),
                    page_count,
                    sample_subsample,
                    preset_subsample,
                ),
                Err(_) => (0, 0.0),
            },
            Err(error) if stop.stopped() || error.code == "cancelled" => {
                return Err(Error::new("cancelled", "DjVu estimate cancelled"));
            }
            Err(_) => (0, 0.0),
        };
        estimates.push(SizeEstimate {
            subsample: preset_subsample,
            resulting_dpi: resulting_dpi(info.source_dpi, preset_subsample),
            estimated_bytes,
            bytes_per_page,
        });
    }
    Ok(estimates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn policy_matches_stable_8b_pixel_cap_and_page_count_recommendations() {
        let metric = PageMetric {
            width: 2000,
            height: 4000,
            dpi: 300,
        };
        let pages_1000 = vec![metric; 1000];
        let src_1000 = estimate_source(1000, 300, Some(&pages_1000), None);
        assert_eq!(src_1000.source_pixels, 8_000_000_000);
        assert_eq!(src_1000.recommended_subsample, 1);
        assert!(preset_allowed(src_1000, Conversion::Original));
        assert!(preset_allowed(src_1000, Conversion::Half));
        assert!(preset_allowed(src_1000, Conversion::Quarter));
        // Page-count >= 700 recommends subsample 4 even when pixel cap allows 1.
        assert_eq!(recommended_direct_subsample(1000, src_1000), 4);
        assert_eq!(recommended_direct_subsample(700, src_1000), 4);
        assert_eq!(recommended_direct_subsample(250, src_1000), 2);
        assert_eq!(recommended_direct_subsample(249, src_1000), 1);

        let pages_1001 = vec![metric; 1001];
        let src_1001 = estimate_source(1001, 300, Some(&pages_1001), None);
        assert_eq!(src_1001.source_pixels, 8_008_000_000);
        assert_eq!(src_1001.recommended_subsample, 2);
        assert!(!preset_allowed(src_1001, Conversion::Original));
        assert!(preset_allowed(src_1001, Conversion::Half));
        assert!(preset_allowed(src_1001, Conversion::Quarter));
        assert!(preset_allowed(src_1001, Conversion::CompactArchival));
        // Pixel-cap recommendation (2) beats small page count (< 250) default (1).
        assert_eq!(recommended_direct_subsample(100, src_1001), 2);

        // Selecting a 10-page subset of the 1001-page DjVu keeps Full Quality allowed.
        let subset: Vec<u32> = (1..=10).collect();
        let src_subset = estimate_source(1001, 300, Some(&pages_1001), Some(&subset));
        assert_eq!(src_subset.source_pixels, 80_000_000);
        assert_eq!(src_subset.recommended_subsample, 1);
        assert!(preset_allowed(src_subset, Conversion::Original));

        // Fallback when page_sizes is None uses 8.5x11 sq in * dpi^2 * page_count.
        let fallback = estimate_source(10, 0, None, None);
        let expected = (10.0 * 300.0 * 300.0 * 8.5 * 11.0_f64).round() as u128;
        assert_eq!(fallback.source_pixels, expected);
    }

    #[test]
    fn estimator_math_matches_stable_sample_page_pixel_cap_and_dpi_rounding() {
        assert_eq!(sample_page_number(1), 1);
        assert_eq!(sample_page_number(2), 1);
        assert_eq!(sample_page_number(3), 1);
        assert_eq!(sample_page_number(10), 3);
        assert_eq!(sample_page_number(100), 33);

        // Normal 300 DPI page (~8.4M px <= 12M px) uses preset subsample unchanged.
        assert_eq!(bounded_sample_subsample(1, 2550, 3300), 1);
        assert_eq!(bounded_sample_subsample(2, 2550, 3300), 2);
        // Oversized 6000x8000 = 48M px -> sqrt(48/12) = 2 -> subsample 1 clamped to 2.
        assert_eq!(bounded_sample_subsample(1, 6000, 8000), 2);
        assert_eq!(bounded_sample_subsample(4, 6000, 8000), 4);

        // Scaling back from clamped subsample 2 for preset 1 multiplies by (2/1)^2 = 4.
        let (total, per_page) = scale_sample_estimate(50_000, 10, 2, 1);
        assert_eq!(per_page, 200_000.0);
        assert_eq!(total, 2_000_000);

        let est = SizeEstimate {
            subsample: 1,
            resulting_dpi: resulting_dpi(150, 4),
            estimated_bytes: total,
            bytes_per_page: per_page,
        };
        assert_eq!(est.resulting_dpi, 38); // Math.round(150 / 4) = 38
        assert_eq!(est.bytes_for_pages(10, 10), 2_000_000);
        assert_eq!(est.bytes_for_pages(3, 10), 600_000);
    }

    #[test]
    fn parses_doc_info_page_sizes_and_outline_replies() {
        let doc_info = json!({"value": {"pageCount": 12, "sourceDpi": 0, "hasOutline": true}});
        assert_eq!(parse_doc_info(&doc_info).unwrap(), (12, 300, true));

        let bad_info = json!({"value": {"pageCount": 0, "sourceDpi": 300, "hasOutline": false}});
        assert!(parse_doc_info(&bad_info).is_err());

        let sizes = json!({"value": [
            {"width": 640, "height": 480, "dpi": 72},
            {"width": 512, "height": 512, "dpi": 300}
        ]});
        assert_eq!(
            parse_page_sizes(&sizes).unwrap(),
            vec![
                PageMetric {
                    width: 640,
                    height: 480,
                    dpi: 72
                },
                PageMetric {
                    width: 512,
                    height: 512,
                    dpi: 300
                }
            ]
        );

        let outline = json!({"value": {
            "raw": [{"title": "Ch 1", "url": "#1", "children": []}],
            "pageComponents": {},
            "pageCount": 12
        }});
        assert!(has_readable_bookmarks(&outline, 12));
        let empty_outline = json!({"value": {"raw": [], "pageComponents": {}, "pageCount": 12}});
        assert!(!has_readable_bookmarks(&empty_outline, 12));
    }

    #[test]
    fn estimate_cache_deduplicates_in_flight_expires_by_ttl_and_evicts_lru() {
        let store = Arc::new(Mutex::new(EstimateStore::default()));
        let key = EstimateKey {
            path: PathBuf::from("/tmp/book.djvu"),
            revision: "rev-1".into(),
            page_count: 10,
            components: Vec::new(),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let sample = vec![SizeEstimate {
            subsample: 1,
            resulting_dpi: 300,
            estimated_bytes: 1_234_567,
            bytes_per_page: 123_456.7,
        }];

        // Concurrent callers share one compute invocation.
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let s1 = store.clone();
        let k1 = key.clone();
        let c1 = calls.clone();
        let out1 = sample.clone();
        let entered1 = entered.clone();
        let release1 = release.clone();
        let t1 = std::thread::spawn(move || {
            EstimateStore::get_or_compute(&s1, k1, &Stop::default(), Instant::now(), |_| {
                c1.fetch_add(1, Ordering::SeqCst);
                entered1.wait();
                let (lock, cv) = &*release1;
                let guard = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout_while(guard, Duration::from_secs(30), |ready| !*ready)
                    .unwrap();
                Ok(out1)
            })
        });
        entered.wait();
        let s2 = store.clone();
        let k2 = key.clone();
        let c2 = calls.clone();
        let out2 = sample.clone();
        let t2 = std::thread::spawn(move || {
            EstimateStore::get_or_compute(&s2, k2, &Stop::default(), Instant::now(), |_| {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(out2)
            })
        });
        assert!(
            EstimateStore::wait_for_waiters(&store, &key, 2, Duration::from_secs(30)),
            "second caller must join in-flight estimate"
        );
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert_eq!(t1.join().unwrap().unwrap(), sample);
        assert_eq!(t2.join().unwrap().unwrap(), sample);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Cache hit avoids recompute.
        let hit = EstimateStore::get_or_compute(
            &store,
            key.clone(),
            &Stop::default(),
            Instant::now(),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![])
            },
        )
        .unwrap();
        assert_eq!(hit, sample);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // TTL expiry recomputes.
        let future = Instant::now() + ESTIMATE_CACHE_TTL + Duration::from_secs(1);
        let refreshed =
            EstimateStore::get_or_compute(&store, key, &Stop::default(), future, |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(sample.clone())
            })
            .unwrap();
        assert_eq!(refreshed, sample);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // LRU eviction keeps at most ESTIMATE_CACHE_MAX_ENTRIES.
        let base = Instant::now();
        for i in 0..(ESTIMATE_CACHE_MAX_ENTRIES + 5) {
            let k = EstimateKey {
                path: PathBuf::from(format!("/tmp/doc-{i}.djvu")),
                revision: "r".into(),
                page_count: 5,
                components: Vec::new(),
            };
            EstimateStore::get_or_compute(
                &store,
                k,
                &Stop::default(),
                base + Duration::from_millis(i as u64),
                |_| Ok(sample.clone()),
            )
            .unwrap();
        }
        assert_eq!(
            store.lock().unwrap().cache.len(),
            ESTIMATE_CACHE_MAX_ENTRIES
        );
    }

    #[test]
    fn reopening_before_old_exit_never_joins_stopping_estimate_and_preserves_siblings() {
        use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool, mpsc};

        let store = Arc::new(Mutex::new(EstimateStore::default()));
        let key = EstimateKey {
            path: PathBuf::from("/tmp/reopen.djvu"),
            revision: "rev-1".into(),
            page_count: 10,
            components: Vec::new(),
        };
        let fresh_sample = vec![SizeEstimate {
            subsample: 1,
            resulting_dpi: 300,
            estimated_bytes: 2_222_222,
            bytes_per_page: 222_222.2,
        }];
        let stale_sample = vec![SizeEstimate {
            subsample: 1,
            resulting_dpi: 300,
            estimated_bytes: 1_111_111,
            bytes_per_page: 111_111.1,
        }];

        // 1. Reopen before old exit: old attempt observes stop but stays blocked until released.
        let (entered1_tx, entered1_rx) = mpsc::channel();
        let observed_stop1 = Arc::new((Mutex::new(false), Condvar::new()));
        let release1 = Arc::new((Mutex::new(false), Condvar::new()));
        let permit1_held = Arc::new(AtomicBool::new(false));
        let stop1 = Stop::default();

        let t1 = {
            let store = store.clone();
            let key = key.clone();
            let stop1 = stop1.clone();
            let observed_stop1 = observed_stop1.clone();
            let release1 = release1.clone();
            let permit1_held = permit1_held.clone();
            let stale_sample = stale_sample.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, key, &stop1, Instant::now(), |shared| {
                    permit1_held.store(true, Ordering::SeqCst);
                    let _ = entered1_tx.send(());
                    let deadline = Instant::now() + Duration::from_secs(30);
                    while !shared.stopped() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    {
                        let (lock, cv) = &*observed_stop1;
                        *lock.lock().unwrap() = shared.stopped();
                        cv.notify_all();
                    }
                    let (lock, cv) = &*release1;
                    let guard = lock.lock().unwrap();
                    let (guard, wait_result) = cv
                        .wait_timeout_while(guard, Duration::from_secs(60), |ready| !*ready)
                        .unwrap();
                    assert!(
                        *guard && !wait_result.timed_out(),
                        "old compute release gate expired before the test released it"
                    );
                    permit1_held.store(false, Ordering::SeqCst);
                    // Even if the old worker produces a late result, it must not poison cache
                    // or remove the replacement in-flight entry.
                    Ok(stale_sample)
                })
            })
        };

        entered1_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("initial compute did not enter within 30 s");
        stop1.stop();
        {
            let (lock, cv) = &*observed_stop1;
            let guard = lock.lock().unwrap();
            let (guard, _) = cv
                .wait_timeout_while(guard, Duration::from_secs(30), |seen| !*seen)
                .unwrap();
            assert!(*guard, "last-waiter cancel must stop the old attempt");
        }
        // Old worker still holds its permit while blocked.
        assert!(permit1_held.load(Ordering::SeqCst));

        // Reopen while old worker has NOT exited yet: must start a fresh attempt (caller 2),
        // and a concurrent caller 3 must still coalesce with caller 2 even after old exits.
        let (entered2_tx, entered2_rx) = mpsc::channel();
        let release2 = Arc::new((Mutex::new(false), Condvar::new()));
        let compute2_calls = Arc::new(AtomicUsize::new(0));

        let t2 = {
            let store = store.clone();
            let key = key.clone();
            let release2 = release2.clone();
            let compute2_calls = compute2_calls.clone();
            let fresh_sample = fresh_sample.clone();
            let permit1_held = permit1_held.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(
                    &store,
                    key,
                    &Stop::default(),
                    Instant::now(),
                    |shared| {
                        compute2_calls.fetch_add(1, Ordering::SeqCst);
                        assert!(
                            !shared.stopped(),
                            "fresh attempt must not inherit the old stop"
                        );
                        assert!(
                            permit1_held.load(Ordering::SeqCst),
                            "replacement compute must enter while the old cancelled compute still holds its permit"
                        );
                        let _ = entered2_tx.send(());
                        let (lock, cv) = &*release2;
                        let guard = lock.lock().unwrap();
                        let (guard, wait_result) = cv
                            .wait_timeout_while(guard, Duration::from_secs(60), |ready| !*ready)
                            .unwrap();
                        assert!(
                            *guard && !wait_result.timed_out(),
                            "replacement compute release gate expired before the test released it"
                        );
                        Ok(fresh_sample)
                    },
                )
            })
        };

        // Wait until caller 2 has definitely entered its own compute (not joined old).
        assert!(
            entered2_rx.recv_timeout(Duration::from_secs(30)).is_ok(),
            "fresh caller must start a new compute rather than joining a stopping attempt"
        );
        assert!(
            permit1_held.load(Ordering::SeqCst),
            "old permit must still be held when replacement compute enters"
        );

        // Now let old attempt exit while caller 2 is still running.
        {
            let (lock, cv) = &*release1;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(
            t1.join().unwrap().is_err(),
            "cancelled caller 1 must observe cancellation"
        );
        assert!(
            !permit1_held.load(Ordering::SeqCst),
            "old permit is released only once old compute exits"
        );

        // Caller 3 arriving after old exit must coalesce with running caller 2, not start #3.
        let t3 = {
            let store = store.clone();
            let key = key.clone();
            let compute2_calls = compute2_calls.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, key, &Stop::default(), Instant::now(), |_| {
                    compute2_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![])
                })
            })
        };
        assert!(
            EstimateStore::wait_for_waiters(&store, &key, 2, Duration::from_secs(30)),
            "caller 3 must coalesce with caller 2"
        );
        {
            let (lock, cv) = &*release2;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert_eq!(t2.join().unwrap().unwrap(), fresh_sample);
        assert_eq!(t3.join().unwrap().unwrap(), fresh_sample);
        assert_eq!(
            compute2_calls.load(Ordering::SeqCst),
            1,
            "old exit must not evict replacement in-flight entry"
        );

        // Cache must hold caller 2's fresh sample, not caller 1's stale sample.
        let cached = EstimateStore::get_or_compute(
            &store,
            key.clone(),
            &Stop::default(),
            Instant::now(),
            |_| panic!("cache should already hold caller 2's fresh estimate"),
        )
        .unwrap();
        assert_eq!(cached, fresh_sample);

        // 2. Surviving sibling: cancelling the leader does not disturb a waiting sibling,
        // and cancelling the sibling afterward stops the shared work.
        let key_sib = EstimateKey {
            path: PathBuf::from("/tmp/sibling.djvu"),
            revision: "rev-2".into(),
            page_count: 5,
            components: Vec::new(),
        };
        let (entered_sib_tx, entered_sib_rx) = mpsc::channel();
        let release_sib = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_leader = Stop::default();
        let saw_stop = Arc::new(AtomicBool::new(false));

        let t_lead = {
            let store = store.clone();
            let key = key_sib.clone();
            let stop_leader = stop_leader.clone();
            let release_sib = release_sib.clone();
            let saw_stop = saw_stop.clone();
            let fresh_sample = fresh_sample.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, key, &stop_leader, Instant::now(), |shared| {
                    let _ = entered_sib_tx.send(());
                    let (lock, cv) = &*release_sib;
                    let guard = lock.lock().unwrap();
                    let (guard, wait_result) = cv
                        .wait_timeout_while(guard, Duration::from_secs(60), |ready| !*ready)
                        .unwrap();
                    assert!(
                        *guard && !wait_result.timed_out(),
                        "sibling compute release gate expired before the test released it"
                    );
                    saw_stop.store(shared.stopped(), Ordering::SeqCst);
                    Ok(fresh_sample)
                })
            })
        };
        entered_sib_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("sibling leader compute did not enter within 30 s");
        let t_follow = {
            let store = store.clone();
            let key = key_sib.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, key, &Stop::default(), Instant::now(), |_| {
                    panic!("sibling must join leader")
                })
            })
        };
        // Wait until follower has joined the in-flight entry.
        assert!(
            EstimateStore::wait_for_waiters(&store, &key_sib, 2, Duration::from_secs(30)),
            "follower must join leader in-flight entry"
        );
        // Cancel leader while follower survives, and wait for the cancel watcher to leave.
        stop_leader.stop();
        assert!(
            EstimateStore::wait_for_waiters(&store, &key_sib, 1, Duration::from_secs(30)),
            "leader cancel watcher must leave in-flight entry"
        );
        {
            let (lock, cv) = &*release_sib;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(t_lead.join().unwrap().is_err());
        assert_eq!(t_follow.join().unwrap().unwrap(), fresh_sample);
        assert!(
            !saw_stop.load(Ordering::SeqCst),
            "surviving sibling must not be disturbed when leader cancels"
        );
    }

    #[test]
    fn estimate_key_tracks_indirect_djvu_components_and_separates_cache_and_in_flight() {
        use crate::engine::ComponentGrant;
        use std::sync::{Arc, Barrier, Mutex};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let index = root.join("index.djvu");
        std::fs::write(&index, b"index").unwrap();
        let base = crate::output::tests::local_source(&root, index);
        let p1 = root.join("low-dpi.djvu");
        let p2 = root.join("high-dpi.djvu");

        let make_source = |fact_p1: &str| {
            let mut source = Source {
                grant: base.grant.clone(),
                destination: base.destination.clone(),
                lease: None,
                edits: None,
                components: Some(Arc::from([
                    (
                        ComponentGrant {
                            name: "low-dpi.djvu".into(),
                            path: p1.clone(),
                        },
                        fact_p1.to_owned(),
                    ),
                    (
                        ComponentGrant {
                            name: "high-dpi.djvu".into(),
                            path: p2.clone(),
                        },
                        "fact-p2-v1".to_owned(),
                    ),
                ])),
                total: 2,
                owner: base.owner,
                store: base.store.clone(),
            };
            let _ = &mut source;
            source
        };

        let key_v1 = EstimateKey::from_source(&make_source("fact-p1-v1"), 2);
        let key_v1_same = EstimateKey::from_source(&make_source("fact-p1-v1"), 2);
        let key_v2 = EstimateKey::from_source(&make_source("fact-p1-v2"), 2);
        assert_eq!(key_v1, key_v1_same);
        assert_ne!(
            key_v1, key_v2,
            "changed sidecar component fact must produce a distinct estimate key"
        );

        let store = Arc::new(Mutex::new(EstimateStore::default()));
        let est_v1 = vec![SizeEstimate {
            subsample: 1,
            resulting_dpi: 300,
            estimated_bytes: 100_000,
            bytes_per_page: 50_000.0,
        }];
        let est_v2 = vec![SizeEstimate {
            subsample: 1,
            resulting_dpi: 300,
            estimated_bytes: 900_000,
            bytes_per_page: 450_000.0,
        }];
        let calls = Arc::new(AtomicUsize::new(0));

        // Same primary and component facts hit cache; changed sidecar fact misses and recomputes.
        let got_v1 = EstimateStore::get_or_compute(
            &store,
            key_v1.clone(),
            &Stop::default(),
            Instant::now(),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(est_v1.clone())
            },
        )
        .unwrap();
        assert_eq!(got_v1, est_v1);
        let hit_v1 = EstimateStore::get_or_compute(
            &store,
            key_v1_same,
            &Stop::default(),
            Instant::now(),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![])
            },
        )
        .unwrap();
        assert_eq!(hit_v1, est_v1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let got_v2 =
            EstimateStore::get_or_compute(&store, key_v2, &Stop::default(), Instant::now(), |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(est_v2.clone())
            })
            .unwrap();
        assert_eq!(got_v2, est_v2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Concurrent distinct component facts must not coalesce in flight.
        let concurrent_store = Arc::new(Mutex::new(EstimateStore::default()));
        let both_running = Arc::new(Barrier::new(2));
        let k_a = EstimateKey::from_source(&make_source("fact-concurrent-a"), 2);
        let k_b = EstimateKey::from_source(&make_source("fact-concurrent-b"), 2);
        let t_a = {
            let store = concurrent_store.clone();
            let barrier = both_running.clone();
            let est = est_v1.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, k_a, &Stop::default(), Instant::now(), |_| {
                    barrier.wait();
                    Ok(est)
                })
            })
        };
        let t_b = {
            let store = concurrent_store.clone();
            let barrier = both_running.clone();
            let est = est_v2.clone();
            std::thread::spawn(move || {
                EstimateStore::get_or_compute(&store, k_b, &Stop::default(), Instant::now(), |_| {
                    barrier.wait();
                    Ok(est)
                })
            })
        };
        assert_eq!(t_a.join().unwrap().unwrap(), est_v1);
        assert_eq!(t_b.join().unwrap().unwrap(), est_v2);
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn real_engine_loads_bundled_and_indirect_djvu_info_and_estimates_sizes() {
        use crate::{engine::ComponentGrant, store::witness};
        use std::path::Path;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();

        // 1. Bundled DjVu with outline bookmarks: metadata + real direct-raster size estimation.
        let bookmarked =
            crate::output::tests::fixture_source(&root, "djvu/sources/bookmark-component-ids.djvu");
        let info = load_info(&bookmarked, &Stop::default()).unwrap();
        assert!(info.page_count >= 1);
        assert!(info.source_dpi > 0);
        assert!(
            info.has_bookmarks,
            "bookmark-component-ids.djvu must report readable bookmarks"
        );
        assert_eq!(
            info.page_sizes.as_ref().map(Vec::len),
            Some(info.page_count as usize)
        );

        let estimates = estimate_sizes(&bookmarked, &info, &Stop::default()).unwrap();
        assert_eq!(estimates.len(), 3);
        for (est, &sub) in estimates.iter().zip(PRESET_SUBSAMPLES.iter()) {
            assert_eq!(est.subsample, sub);
            assert_eq!(est.resulting_dpi, resulting_dpi(info.source_dpi, sub));
            assert!(
                est.estimated_bytes > 0,
                "subsample {sub} must produce a non-zero estimate"
            );
        }
        // Second call returns cached result identically.
        let cached = estimate_sizes(&bookmarked, &info, &Stop::default()).unwrap();
        assert_eq!(cached, estimates);

        // 2. Indirect DjVu with granted sibling components.
        let mut indirect =
            crate::output::tests::fixture_source(&root, "djvu/sources/indirect/index.djvu");
        let components = ["low-dpi.djvu", "high-dpi.djvu"].map(|name| {
            let path = root.join(name);
            let original = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/djvu/sources/indirect")
                .join(name);
            fs::copy(original, &path).unwrap();
            let fact = witness::path_fact(&path).unwrap().unwrap();
            (
                ComponentGrant {
                    name: name.into(),
                    path,
                },
                fact,
            )
        });
        indirect.components = Some(Arc::from(components));
        let ind_info = load_info(&indirect, &Stop::default()).unwrap();
        assert_eq!(ind_info.page_count, 2);
        assert!(!ind_info.has_bookmarks);
        assert_eq!(
            ind_info.page_sizes,
            Some(vec![
                PageMetric {
                    width: 640,
                    height: 480,
                    dpi: 72
                },
                PageMetric {
                    width: 512,
                    height: 512,
                    dpi: 300
                },
            ])
        );
    }
}
