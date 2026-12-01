//! Memory and worker planning for batch page processing.
use crate::cache::{ByteLru, PageCache, SourceFingerprint, DEFAULT_CACHE_BUDGET_BYTES};
use crate::domain::options::OutputMode;
use crate::engine::render_plan::BILEVEL_ENLARGEMENT_PEAK_BYTES_PER_PIXEL;
use crate::engine::staged_input::{invalid, map_raster_error};
use crate::io::raster;
use evb_native_support::NativeError;
use std::error::Error;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlanningOperation {
    Analyze,
    Render,
}

#[derive(Clone, Debug)]
pub(crate) struct PageDescriptor {
    pub(crate) input_path: PathBuf,
    pub(crate) source_page_index: usize,
    pub(crate) options: CleanupOptionsView,
    pub(crate) trusted_foreground_mask_path: Option<PathBuf>,
    pub(crate) trusted_mrc_background_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) struct CleanupOptionsView {
    pub(crate) max_pixels: u64,
    pub(crate) max_dimension: u32,
    pub(crate) output_mode: OutputMode,
    pub(crate) source_has_bilevel_layer: bool,
    pub(crate) thickness: i8,
    /// Horizontal (`left + right`) and vertical (`top + bottom`) margin padding
    /// in base raster pixels when cropping is enabled, otherwise `(0.0, 0.0)`.
    pub(crate) margins_px: (f64, f64),
    /// The raster resolution of a page whose B&W leaves may be enlarged
    /// before thresholding; `None` when its options rule that out.
    pub(crate) bilevel_enlargement_dpi: Option<f64>,
}

pub(crate) trait PlanningManifest {
    fn operation(&self) -> PlanningOperation;
    fn host_memory_bytes(&self) -> Option<u64>;
    fn staged_input_window(&self) -> Option<usize>;
    fn staged_input_peak_pixels(&self) -> Option<u64>;
    fn page_count(&self) -> usize;
    fn page(&self, index: usize) -> PageDescriptor;
}

pub(crate) fn manifest_cache(
    operation: PlanningOperation,
    host_memory_bytes: Option<u64>,
) -> Arc<Mutex<ByteLru>> {
    Arc::new(Mutex::new(ByteLru::new(cache_budget_bytes(
        operation,
        host_memory_bytes,
    ))))
}

pub(crate) fn page_cache_for(
    page: &PageDescriptor,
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
pub(crate) fn run_page_jobs_with_worker_threads<M, T, F>(
    manifest: &M,
    is_canceled: &AtomicBool,
    task: F,
    worker_threads: usize,
    processing_threads: usize,
) -> Result<Vec<T>, Box<dyn Error>>
where
    M: PlanningManifest + Sync,
    T: Send,
    F: Fn((usize, &PageDescriptor)) -> Result<T, NativeError> + Send + Sync,
{
    run_regular_page_jobs(
        manifest,
        is_canceled,
        task,
        worker_threads,
        processing_threads,
    )
}

fn env_max_threads() -> Option<usize> {
    std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&threads| threads >= 1)
}

#[cfg(test)]
pub(crate) fn processing_worker_threads() -> usize {
    processing_worker_threads_for_host(
        evb_native_support::host_worker_threads(),
        None,
        env_max_threads(),
    )
}

pub(crate) fn processing_worker_threads_with_limit(max_threads: Option<usize>) -> usize {
    processing_worker_threads_for_host(
        evb_native_support::host_worker_threads(),
        max_threads,
        env_max_threads(),
    )
}

pub(crate) fn processing_worker_threads_for_host(
    host_limit: usize,
    explicit_limit: Option<usize>,
    env_limit: Option<usize>,
) -> usize {
    let host_limit = host_limit.max(1);
    match explicit_limit.or(env_limit) {
        Some(limit) => host_limit.min(limit.max(1)).max(1),
        None => host_limit,
    }
}

/// Split the processing threads between the page workers, earlier workers
/// taking the remainder, so every thread belongs to exactly one page.
fn page_pool_sizes(page_workers: usize, processing_threads: usize) -> Vec<usize> {
    let page_workers = page_workers.clamp(1, processing_threads.max(1));
    let share = processing_threads.max(1) / page_workers;
    let remainder = processing_threads.max(1) % page_workers;
    (0..page_workers)
        .map(|worker| share + usize::from(worker < remainder))
        .collect()
}

/// Run page jobs with at most `worker_threads` pages in flight, a
/// memory-derived limit, over `processing_threads` CPU threads.
///
/// Each page worker owns its own Rayon pool for the page's nested stages
/// (thresholding, morphology, composition and resampling). With one shared
/// pool, a page waiting on one of its own parallel stages let its thread take
/// up a whole other page and could not resume until that page finished, so
/// the first pages of a document finished last and most cores sat idle.
pub(crate) fn run_regular_page_jobs<M, T, F>(
    manifest: &M,
    is_canceled: &AtomicBool,
    task: F,
    worker_threads: usize,
    processing_threads: usize,
) -> Result<Vec<T>, Box<dyn Error>>
where
    M: PlanningManifest + Sync,
    T: Send,
    F: Fn((usize, &PageDescriptor)) -> Result<T, NativeError> + Send + Sync,
{
    let results: Vec<Result<T, NativeError>> = {
        let pools = page_pool_sizes(
            worker_threads.min(manifest.page_count()).max(1),
            processing_threads,
        )
        .into_iter()
        .enumerate()
        .map(|(worker, threads)| {
            scan_primitives::parallel::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(move |index| format!("scan-cleanup-page-{worker}-{index}"))
                .build()
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(format!("Unable to initialize page workers: {error}")))?;
        type PageOutcome<T> = Result<Result<T, NativeError>, Box<dyn std::any::Any + Send>>;
        struct DispatchState<T> {
            next_page: usize,
            failure_observed: bool,
            outcomes: Vec<Option<PageOutcome<T>>>,
        }
        let state = Mutex::new(DispatchState {
            next_page: 0,
            failure_observed: false,
            outcomes: (0..manifest.page_count()).map(|_| None).collect(),
        });

        // The page workers are ordinary scoped OS threads. They wait outside
        // Rayon, while each admitted page enters its worker's own pool through
        // `install`, so the pool's threads only ever run that page's stages.
        thread::scope(|scope| {
            for pool in &pools {
                let state = &state;
                let task = &task;
                scope.spawn(move || loop {
                    let index = {
                        let mut state = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if state.failure_observed
                            || is_canceled.load(Ordering::Acquire)
                            || state.next_page >= manifest.page_count()
                        {
                            state.failure_observed |= is_canceled.load(Ordering::Acquire);
                            return;
                        }
                        let index = state.next_page;
                        state.next_page += 1;
                        index
                    };
                    let page = manifest.page(index);
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        pool.install(|| task((index, &page)))
                    }));
                    let mut state = state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.failure_observed |= outcome.as_ref().map_or(true, Result::is_err);
                    state.outcomes[index] = Some(outcome);
                });
            }
        });
        let DispatchState {
            outcomes,
            failure_observed,
            ..
        } = state
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if failure_observed || is_canceled.load(Ordering::Acquire) {
            // The cancellation decision is made as soon as any page fails,
            // but retain the old ordered-result contract when multiple active
            // pages fail at different times. Panics are captured only long
            // enough to guarantee every submitted page reports completion;
            // the earliest submitted panic is then resumed.
            for outcome in outcomes.into_iter().flatten() {
                match outcome {
                    Err(panic) => std::panic::resume_unwind(panic),
                    Ok(Err(error)) => return Err(error.into()),
                    Ok(Ok(_)) => {}
                }
            }
            return Err(if is_canceled.load(Ordering::Acquire) {
                crate::engine::cancellation_error().into()
            } else {
                unreachable!("page dispatcher observed a failure without recording it")
            });
        }
        outcomes
            .into_iter()
            .map(|outcome| {
                outcome
                    .expect("page dispatcher completed every submitted page")
                    .expect("successful page dispatcher cannot retain a panic")
            })
            .collect()
    };
    results
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

#[cfg(test)]
pub(crate) fn page_worker_threads<M: PlanningManifest>(manifest: &M) -> Result<usize, NativeError> {
    // Every page in flight needs at least one processing thread of its own.
    page_worker_threads_with_limit(manifest, processing_worker_threads())
}

pub(crate) fn page_worker_threads_with_limit<M: PlanningManifest>(
    manifest: &M,
    processing_threads: usize,
) -> Result<usize, NativeError> {
    // Every page in flight needs at least one processing thread of its own.
    page_worker_threads_on(manifest, processing_threads.max(1))
}

/// Tests that assert a pool width sized for this many logical CPUs rather
/// than the host's.
#[cfg(test)]
const TEST_PARALLELISM: usize = 8;

fn page_worker_threads_on<M: PlanningManifest>(
    manifest: &M,
    available_parallelism: usize,
) -> Result<usize, NativeError> {
    if manifest.page_count() > 1 {
        let threads = manifest_worker_threads_on(manifest, available_parallelism)?;
        // Never lease more staged inputs than the owning process promised to
        // keep on disk: a wider page pool would demand a wider raster window
        // than the scratch budget admitted.
        Ok(manifest
            .staged_input_window()
            .map_or(threads, |window| threads.min(window.max(1))))
    } else {
        Ok(1)
    }
}
pub(crate) const FALLBACK_SYSTEM_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const GRAY_PEAK_BYTES_PER_PIXEL: u64 = 40;
pub(crate) const COLOR_PEAK_BYTES_PER_PIXEL: u64 = 80;

fn manifest_worker_threads_on<M: PlanningManifest>(
    manifest: &M,
    available: usize,
) -> Result<usize, NativeError> {
    let staged_inputs = manifest.staged_input_window().is_some();
    let measured_peak_page_bytes = (0..manifest.page_count())
        .map(|index| {
            let page = manifest.page(index);
            let options = &page.options;
            // A staged window renders page rasters on request, so some inputs
            // are legitimately absent here. Those pages are measured by the
            // declared document peak below rather than by opening a file that
            // does not exist yet.
            if staged_inputs && !page.input_path.exists() {
                return Ok(0);
            }
            let (width, height) = raster::read_dimensions(
                &page.input_path,
                options.max_pixels,
                options.max_dimension,
            )
            .map_err(|error| map_raster_error(error, &page.input_path, page.source_page_index))?;
            Ok(
                estimate_peak_page_bytes(width, height, manifest.operation(), options.output_mode)
                    .saturating_add(enlarged_leaves_peak_bytes(
                        width,
                        height,
                        manifest.operation(),
                        options,
                    )),
            )
        })
        .collect::<Result<Vec<_>, NativeError>>()?
        .into_iter()
        .max()
        .unwrap_or(1);
    let declared_peak_page_bytes = manifest.staged_input_peak_pixels().map_or(0, |pixels| {
        peak_page_bytes_for_pixels(pixels, manifest.operation(), OutputMode::Auto)
    });
    let peak_page_bytes = measured_peak_page_bytes.max(declared_peak_page_bytes);
    let total_memory = manifest
        .host_memory_bytes()
        .unwrap_or(FALLBACK_SYSTEM_MEMORY_BYTES);
    let process_budget = total_memory.saturating_mul(40) / 100;
    let worker_budget = process_budget
        .saturating_sub(
            cache_budget_bytes(manifest.operation(), manifest.host_memory_bytes()) as u64,
        );
    Ok(adaptive_thread_count(
        available,
        manifest.page_count(),
        worker_budget,
        peak_page_bytes,
    ))
}

/// Calibrated against the resident high-water mark a page actually reaches,
/// not against a sum of the live buffers `run_page` and `clean_region` name.
/// Counting only the named buffers modelled a gray page at twelve bytes per
/// pixel and missed real peak RSS by ~3.3x, because the high-water mark also
/// carries transient scratch inside the stage pipeline and pages the allocator
/// has freed but not returned to the OS. A worker budget divided by an
/// optimistic figure admits threads the host cannot hold, so the multiplier
/// used for sizing is the measured one.
pub(crate) fn estimate_peak_page_bytes(
    width: usize,
    height: usize,
    operation: PlanningOperation,
    output_mode: OutputMode,
) -> u64 {
    peak_page_bytes_for_pixels(
        (width as u64).saturating_mul(height as u64),
        operation,
        output_mode,
    )
}

/// The extra resident memory a page reaches when its B&W leaves threshold on
/// an enlarged grid. A spread's two leaves render together, each within its
/// own leaf budget, so the page is charged as two half-width leaves: an upper
/// bound for a single page too.
pub(crate) fn enlarged_leaves_peak_bytes(
    width: usize,
    height: usize,
    operation: PlanningOperation,
    options: &CleanupOptionsView,
) -> u64 {
    let Some(dpi) = options
        .bilevel_enlargement_dpi
        .filter(|_| operation == PlanningOperation::Render)
    else {
        return 0;
    };
    let target_scale = (crate::engine::render_plan::BILEVEL_ENLARGEMENT_TARGET_DPI / dpi)
        .min(crate::engine::render_plan::BILEVEL_ENLARGEMENT_MAX_SCALE);
    if !dpi.is_finite()
        || dpi <= 0.0
        || dpi >= crate::engine::render_plan::BILEVEL_ENLARGEMENT_TARGET_DPI - 1.0
        || !target_scale.is_finite()
        || target_scale < crate::engine::render_plan::BILEVEL_ENLARGEMENT_MIN_SCALE
    {
        return 0;
    }
    // An off-center split or a content crop can shrink a large sheet into the
    // enlargement band, and added margins can grow a small sheet's leaves.
    // Charge the padded sheet scaled up to the two-leaf cap.
    let dim = u64::from(options.max_dimension);
    let leaf_cap = options
        .max_pixels
        .min(crate::engine::render_plan::BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS)
        .min(dim.saturating_mul(dim));
    let (margin_x, margin_y) = options.margins_px;
    let padded_w = width as f64 + 2.0 * margin_x.max(0.0);
    let padded_h = height as f64 + margin_y.max(0.0);
    let scaled_total = (padded_w * padded_h * target_scale * target_scale).ceil();
    let max_total = leaf_cap.saturating_mul(2);
    let enlarged_pixels = if scaled_total.is_finite() && scaled_total >= 0.0 {
        (scaled_total as u64).min(max_total)
    } else {
        max_total
    };
    enlarged_pixels.saturating_mul(BILEVEL_ENLARGEMENT_PEAK_BYTES_PER_PIXEL)
}

pub(crate) fn peak_page_bytes_for_pixels(
    pixels: u64,
    operation: PlanningOperation,
    output_mode: OutputMode,
) -> u64 {
    let decodes_color = operation == PlanningOperation::Analyze
        || matches!(
            output_mode,
            OutputMode::Color | OutputMode::Mixed | OutputMode::Auto
        );
    let multiplier = if decodes_color {
        COLOR_PEAK_BYTES_PER_PIXEL
    } else {
        GRAY_PEAK_BYTES_PER_PIXEL
    };
    pixels.saturating_mul(multiplier)
}

pub(crate) fn adaptive_thread_count(
    available_parallelism: usize,
    page_count: usize,
    memory_budget_bytes: u64,
    peak_page_bytes: u64,
) -> usize {
    if page_count == 0 {
        return 1;
    }
    let cpu_limit = available_parallelism.min(page_count.max(1));
    let memory_limit = if peak_page_bytes == 0 {
        page_count
    } else {
        (memory_budget_bytes / peak_page_bytes).max(1) as usize
    };
    cpu_limit.min(memory_limit).min(page_count).max(1)
}

pub(crate) fn cache_budget_bytes(
    operation: PlanningOperation,
    host_memory_bytes: Option<u64>,
) -> usize {
    let total_memory = host_memory_bytes.unwrap_or(FALLBACK_SYSTEM_MEMORY_BYTES);
    // Analyze retains decoded sources because reconciliation may replay them.
    // Render retains analysis-stage artifacts but deliberately does not retain
    // decoded page inputs, so reserve half as much cache memory while keeping
    // a non-zero budget for those reusable stages.
    let denominator = match operation {
        PlanningOperation::Analyze => 10,
        PlanningOperation::Render => 20,
    };
    let cap = match operation {
        PlanningOperation::Analyze => DEFAULT_CACHE_BUDGET_BYTES,
        // Stage artifacts remain reusable during a render, but decoded page
        // inputs no longer occupy this shared LRU. Keep half the normal cap
        // available for those artifacts instead of reserving no cache at all.
        PlanningOperation::Render => DEFAULT_CACHE_BUDGET_BYTES / 2,
    };
    cap.min(memory_budget_as_usize(
        total_memory as u128,
        denominator as u128,
    ))
}

fn memory_budget_as_usize(total_memory: u128, denominator: u128) -> usize {
    usize::try_from(total_memory / denominator).unwrap_or(usize::MAX)
}
#[cfg(test)]
mod tests {
    use super::manifest_cache;
    use super::*;
    use crate::engine::page_statistics::{derive_page_ink_contexts, derive_page_ink_sample};
    use crate::engine::staged_input::{
        with_announced_staged_page_input, LeaseEvent, StagedLeaseDescriptor,
    };
    use crate::{CleanupOptions, OutputMode};
    use evb_native_support::{NativeError, NativeErrorCode};
    use scan_primitives::GrayImage;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc, Arc, Mutex,
        },
        thread,
        time::Duration,
    };

    static NEVER_CANCELED: AtomicBool = AtomicBool::new(false);

    #[derive(Clone)]
    struct TypedTestManifest {
        operation: PlanningOperation,
        host_memory_bytes: Option<u64>,
        staged_input_window: Option<usize>,
        staged_input_peak_pixels: Option<u64>,
        pages: Vec<PageDescriptor>,
    }

    impl PlanningManifest for TypedTestManifest {
        fn operation(&self) -> PlanningOperation {
            self.operation
        }
        fn host_memory_bytes(&self) -> Option<u64> {
            self.host_memory_bytes
        }
        fn staged_input_window(&self) -> Option<usize> {
            self.staged_input_window
        }
        fn staged_input_peak_pixels(&self) -> Option<u64> {
            self.staged_input_peak_pixels
        }
        fn page_count(&self) -> usize {
            self.pages.len()
        }
        fn page(&self, index: usize) -> PageDescriptor {
            self.pages[index].clone()
        }
    }

    fn typed_test_manifest(
        dir: &Path,
        page_count: usize,
        staged_input_window: Option<usize>,
    ) -> TypedTestManifest {
        TypedTestManifest {
            operation: PlanningOperation::Analyze,
            host_memory_bytes: Some(32 * 1024 * 1024 * 1024),
            staged_input_window,
            staged_input_peak_pixels: None,
            pages: (0..page_count)
                .map(|index| PageDescriptor {
                    input_path: dir.join(format!("page-{index}.png")),
                    source_page_index: index,
                    options: CleanupOptionsView {
                        max_pixels: 1_000_000,
                        max_dimension: 4_096,
                        output_mode: OutputMode::Bw,
                        source_has_bilevel_layer: false,
                        thickness: 0,
                        margins_px: (0.0, 0.0),
                        bilevel_enlargement_dpi: None,
                    },
                    trusted_foreground_mask_path: None,
                    trusted_mrc_background_path: None,
                })
                .collect(),
        }
    }

    fn typed_manifest_with(
        operation: PlanningOperation,
        host_memory_bytes: Option<u64>,
        pages: Vec<PageDescriptor>,
    ) -> TypedTestManifest {
        TypedTestManifest {
            operation,
            host_memory_bytes,
            staged_input_window: None,
            staged_input_peak_pixels: None,
            pages,
        }
    }

    fn typed_page(
        input_path: PathBuf,
        source_page_index: usize,
        output_mode: OutputMode,
    ) -> PageDescriptor {
        PageDescriptor {
            input_path,
            source_page_index,
            options: CleanupOptionsView {
                max_pixels: 1_000_000_000,
                max_dimension: 100_000,
                output_mode,
                source_has_bilevel_layer: false,
                thickness: 0,
                margins_px: (0.0, 0.0),
                bilevel_enlargement_dpi: None,
            },
            trusted_foreground_mask_path: None,
            trusted_mrc_background_path: None,
        }
    }

    #[test]
    fn page_pools_split_every_processing_thread_between_the_pages() {
        assert_eq!(page_pool_sizes(10, 10), vec![1; 10]);
        assert_eq!(page_pool_sizes(3, 10), vec![4, 3, 3]);
        assert_eq!(page_pool_sizes(1, 10), vec![10]);
        // More pages than threads never leaves a page without a thread.
        assert_eq!(page_pool_sizes(16, 4), vec![1; 4]);
        assert_eq!(page_pool_sizes(0, 0), vec![1]);
    }

    #[test]
    fn staged_page_inputs_are_produced_on_demand_within_the_window() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-staged-window-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let window = 2usize;
        let manifest = typed_test_manifest(&dir, 8, Some(window));
        let leases: Mutex<Vec<(LeaseEvent, usize)>> = Mutex::new(Vec::new());
        /// What a real producer keeps: which rasters are on disk, and which of
        /// them the sidecar currently holds a lease on. Both live under one
        /// lock so an eviction decision cannot race a lease it must honour.
        #[derive(Default)]
        struct ProducerWindow {
            resident: Vec<usize>,
            leased: Vec<usize>,
        }
        let producer: Mutex<ProducerWindow> = Mutex::new(ProducerWindow::default());
        let peak_resident = AtomicUsize::new(0);
        let announce = |stage: LeaseEvent, page_number: usize, total_pages: usize| {
            assert_eq!(total_pages, 8);
            leases.lock().unwrap().push((stage, page_number));
            let page_index = page_number - 1;
            match stage {
                LeaseEvent::Required => {
                    // The producer window: publish the requested page, first
                    // evicting a resident raster nothing holds a lease on. Pages
                    // can be analysed concurrently, so evicting the oldest
                    // resident page regardless of its lease would delete a
                    // raster another worker is still reading.
                    let mut producer = producer.lock().unwrap();
                    while producer.resident.len() >= window {
                        let Some(victim) = producer
                            .resident
                            .iter()
                            .position(|resident| !producer.leased.contains(resident))
                        else {
                            // Every resident raster is leased. The peak
                            // assertion below is what reports the overshoot;
                            // dropping a leased raster here would hide it as a
                            // read failure instead.
                            break;
                        };
                        let evicted = producer.resident.remove(victim);
                        fs::remove_file(dir.join(format!("page-{evicted}.png"))).unwrap();
                    }
                    fs::write(
                        dir.join(format!("page-{page_index}.png")),
                        format!("page-{page_index}"),
                    )
                    .unwrap();
                    if !producer.resident.contains(&page_index) {
                        producer.resident.push(page_index);
                    }
                    producer.leased.push(page_index);
                    peak_resident.fetch_max(producer.resident.len(), Ordering::AcqRel);
                }
                LeaseEvent::Released => {
                    let mut producer = producer.lock().unwrap();
                    let held = producer
                        .leased
                        .iter()
                        .position(|leased| *leased == page_index)
                        .expect("a release must name a page this producer leased");
                    producer.leased.remove(held);
                }
            }
            Ok(())
        };

        let processed = run_page_jobs_with_worker_threads(
            &manifest,
            &NEVER_CANCELED,
            |(index, page)| {
                let page_descriptor = &manifest.pages[index];
                with_announced_staged_page_input(
                    &StagedLeaseDescriptor {
                        input_path: page_descriptor.input_path.clone(),
                        page_number: page_descriptor.source_page_index.saturating_add(1),
                        total_pages: manifest.pages.len(),
                        enabled: manifest.staged_input_window.is_some(),
                    },
                    &announce,
                    &NEVER_CANCELED,
                    || {
                        let bytes = fs::read(&page.input_path).map_err(|error| {
                            NativeError::new(NativeErrorCode::Io, format!("page {index}: {error}"))
                        })?;
                        assert_eq!(bytes, format!("page-{index}").as_bytes());
                        Ok(index)
                    },
                )
            },
            page_worker_threads(&manifest).unwrap(),
            processing_worker_threads(),
        )
        .unwrap();

        assert_eq!(processed, (0..8).collect::<Vec<_>>());
        assert!(
            peak_resident.load(Ordering::Acquire) <= window,
            "the producer must never exceed the staged window"
        );
        let leases = leases.into_inner().unwrap();
        // Every acquisition is paired with exactly one release, and no page is
        // read without announcing its lease first.
        for page_number in 1..=8 {
            let required = leases
                .iter()
                .filter(|(stage, number)| *stage == LeaseEvent::Required && *number == page_number)
                .count();
            let released = leases
                .iter()
                .filter(|(stage, number)| *stage == LeaseEvent::Released && *number == page_number)
                .count();
            assert_eq!((page_number, required), (page_number, 1));
            assert_eq!((page_number, released), (page_number, 1));
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_page_pool_never_exceeds_the_staged_window() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-staged-threads-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = typed_test_manifest(&dir, 64, Some(2));
        // The unbounded baseline needs measurable inputs; the staged variants
        // below are the ones that must hold with the rasters still unrendered.
        for page in &manifest.pages {
            fs::write(
                &page.input_path,
                crate::io::png::encode_gray(&GrayImage::new(64, 64, 240)).unwrap(),
            )
            .unwrap();
        }
        let unbounded = {
            let mut manifest = manifest.clone();
            manifest.staged_input_window = None;
            page_worker_threads(&manifest).unwrap()
        };
        assert!(unbounded >= 1);
        assert_eq!(
            page_worker_threads(&manifest).unwrap(),
            unbounded.min(2),
            "a two-page window may never lease more than two pages"
        );
        manifest.staged_input_window = Some(1);
        assert_eq!(page_worker_threads(&manifest).unwrap(), 1);

        // With the rasters not yet staged the pool is still sized, and the
        // producer's declared document peak is what bounds it.
        manifest.staged_input_window = Some(16);
        for page in &manifest.pages {
            fs::remove_file(&page.input_path).unwrap();
        }
        let unmeasured = page_worker_threads(&manifest).unwrap();
        assert!(unmeasured >= 1);
        manifest.staged_input_peak_pixels = Some(1_000_000_000);
        assert_eq!(
            page_worker_threads(&manifest).unwrap(),
            1,
            "a declared gigapixel peak must collapse the pool to one page"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adaptive_threads_respect_cpu_pages_and_memory() {
        assert_eq!(adaptive_thread_count(1, 20, 10_000, 1_000), 1);
        assert_eq!(adaptive_thread_count(16, 20, 10_000, 1_000), 10);
        assert_eq!(adaptive_thread_count(16, 3, 10_000, 1_000), 3);
        assert_eq!(adaptive_thread_count(2, 20, 10_000, 1_000), 2);
        assert_eq!(adaptive_thread_count(16, 20, 1_500, 1_000), 1);
        assert_eq!(adaptive_thread_count(16, 0, 10_000, 1_000), 1);
    }

    #[test]
    fn operation_aware_cache_reservation_keeps_render_stage_budget() {
        let analyze = cache_budget_bytes(PlanningOperation::Analyze, Some(8 * 1024 * 1024 * 1024));
        let render = cache_budget_bytes(PlanningOperation::Render, Some(8 * 1024 * 1024 * 1024));

        assert!(render > 0);
        assert!(render < analyze);
    }

    #[test]
    fn cache_budget_saturates_when_the_quotient_exceeds_usize() {
        let quotient_above_usize = usize::MAX as u128 + 1;
        assert_eq!(memory_budget_as_usize(quotient_above_usize, 1), usize::MAX);
    }

    #[test]
    fn page_cache_paths_are_stable_without_decoder_policy() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-decode-cache-policy-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(32, 24, 240)).unwrap(),
        )
        .unwrap();
        let page = typed_page(input, 0, OutputMode::Color);
        let render_cache = manifest_cache(PlanningOperation::Render, None);
        let render_page_cache = page_cache_for(&page, &render_cache).unwrap();
        let render_key = crate::cache::StageCacheKey::decoded(
            &render_page_cache.source,
            true,
            &CleanupOptions::default(),
        );
        assert!(render_cache
            .lock()
            .unwrap()
            .get::<crate::io::raster::DecodedRaster>(&render_key)
            .is_none());

        let analyze_cache = manifest_cache(PlanningOperation::Analyze, None);
        let analyze_page_cache = page_cache_for(&page, &analyze_cache).unwrap();
        assert_eq!(analyze_page_cache.source, render_page_cache.source);
        assert!(analyze_cache
            .lock()
            .unwrap()
            .get::<crate::io::raster::DecodedRaster>(&render_key)
            .is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn trusted_ink_prepass_uses_the_bounded_page_pool() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-ink-prepass-bound-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        let mask = dir.join("foreground.png");
        let background = dir.join("background.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(100, 50, 240)).unwrap(),
        )
        .unwrap();
        let mut selection = GrayImage::new(100, 50, 0);
        for y in 4..14 {
            for x in 10..90 {
                selection.set(x, y, 255);
            }
        }
        crate::io::png::write_gray_atomic(&mask, &selection).unwrap();
        crate::io::png::write_gray_atomic(&background, &GrayImage::new(50, 25, 240)).unwrap();
        let manifest = TypedTestManifest {
            operation: PlanningOperation::Render,
            host_memory_bytes: Some(32 * 1024 * 1024 * 1024),
            staged_input_window: None,
            staged_input_peak_pixels: None,
            pages: (0..12)
                .map(|index| PageDescriptor {
                    input_path: input.clone(),
                    source_page_index: index,
                    options: CleanupOptionsView {
                        max_pixels: 1_000_000_000,
                        max_dimension: 100_000,
                        output_mode: OutputMode::Bw,
                        source_has_bilevel_layer: true,
                        thickness: 0,
                        margins_px: (0.0, 0.0),
                        bilevel_enlargement_dpi: None,
                    },
                    trusted_foreground_mask_path: Some(mask.clone()),
                    trusted_mrc_background_path: Some(background.clone()),
                })
                .collect(),
        };

        assert!(manifest_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap() > 1);
        let samples = run_page_jobs_with_worker_threads(
            &manifest,
            &NEVER_CANCELED,
            |(_, page)| derive_page_ink_sample(page),
            page_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap(),
            processing_worker_threads(),
        )
        .unwrap();
        let contexts = derive_page_ink_contexts(&samples);
        assert_eq!(contexts.len(), 12);
        assert!(contexts.iter().all(Option::is_some));
        assert_eq!(contexts[0], contexts[11]);
        let _ = fs::remove_dir_all(dir);
    }

    fn scheduler_test_manifest(dir: &Path, page_count: usize) -> TypedTestManifest {
        let input = dir.join("scheduler-input.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(100, 50, 240)).unwrap(),
        )
        .unwrap();
        typed_manifest_with(
            PlanningOperation::Render,
            Some(1_400_000),
            (0..page_count)
                .map(|index| typed_page(input.clone(), index, OutputMode::Bw))
                .collect(),
        )
    }

    #[test]
    fn page_dispatcher_maintains_a_sliding_bound_and_ordered_results() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-page-dispatcher-window-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = scheduler_test_manifest(&dir, 4);
        assert_eq!(
            page_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap(),
            2
        );

        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let later_page_started_while_first_was_live = Arc::new(AtomicBool::new(false));
        let (first_started_tx, first_started_rx) = mpsc::channel();
        let (second_started_tx, second_started_rx) = mpsc::channel();
        let (release_first_tx, release_first_rx) = mpsc::channel();
        let (later_started_tx, later_started_rx) = mpsc::channel();
        let (release_second_tx, release_second_rx) = mpsc::channel();
        let release_first_rx = Arc::new(Mutex::new(release_first_rx));
        let release_second_rx = Arc::new(Mutex::new(release_second_rx));
        let dispatcher = thread::spawn({
            let live = Arc::clone(&live);
            let peak = Arc::clone(&peak);
            let later_page_started_while_first_was_live =
                Arc::clone(&later_page_started_while_first_was_live);
            let release_first_rx = Arc::clone(&release_first_rx);
            let release_second_rx = Arc::clone(&release_second_rx);
            move || {
                run_regular_page_jobs(
                    &manifest,
                    &NEVER_CANCELED,
                    move |(index, _)| {
                        let current = live.fetch_add(1, Ordering::AcqRel) + 1;
                        peak.fetch_max(current, Ordering::AcqRel);
                        match index {
                            0 => {
                                first_started_tx.send(()).unwrap();
                                release_first_rx
                                    .lock()
                                    .unwrap()
                                    .recv_timeout(Duration::from_secs(2))
                                    .unwrap();
                            }
                            1 => {
                                second_started_tx.send(()).unwrap();
                                release_second_rx
                                    .lock()
                                    .unwrap()
                                    .recv_timeout(Duration::from_secs(2))
                                    .unwrap();
                            }
                            2 if current >= 2 => {
                                later_page_started_while_first_was_live
                                    .store(true, Ordering::Release);
                                later_started_tx.send(()).unwrap();
                            }
                            _ => {}
                        }
                        live.fetch_sub(1, Ordering::AcqRel);
                        Ok::<_, NativeError>(index)
                    },
                    2,
                    2,
                )
                .map_err(|error| error.to_string())
            }
        });
        first_started_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        second_started_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        release_first_tx.send(()).unwrap();
        later_started_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        release_second_tx.send(()).unwrap();
        let run = dispatcher.join().unwrap().unwrap();

        assert_eq!(run, vec![0, 1, 2, 3]);
        assert!(later_page_started_while_first_was_live.load(Ordering::Acquire));
        assert!(peak.load(Ordering::Acquire) <= 2);
        assert_eq!(live.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn page_dispatcher_completes_with_one_processing_thread() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-page-dispatcher-single-cpu-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = scheduler_test_manifest(&dir, 4);

        let run = run_regular_page_jobs(
            &manifest,
            &NEVER_CANCELED,
            |(index, _)| Ok::<_, NativeError>(index),
            2,
            1,
        )
        .unwrap();

        assert_eq!(run, vec![0, 1, 2, 3]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_page_waiting_on_its_own_stage_never_takes_up_another_page() {
        // A page whose parallel stage is still running elsewhere leaves its
        // thread waiting. With one pool shared by every page, that thread
        // started a whole other page and the waiting page could not resume
        // until it finished, so early pages finished last.
        thread_local! {
            static PAGES_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-page-dispatcher-nesting-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = scheduler_test_manifest(&dir, 32);
        let deepest = AtomicUsize::new(0);

        let run = run_regular_page_jobs(
            &manifest,
            &NEVER_CANCELED,
            |(index, _)| {
                let pages = PAGES_ON_THIS_THREAD.with(|pages| {
                    pages.set(pages.get() + 1);
                    pages.get()
                });
                deepest.fetch_max(pages, Ordering::AcqRel);
                for _ in 0..4 {
                    rayon::join(
                        || thread::sleep(Duration::from_millis(1)),
                        || thread::sleep(Duration::from_millis(6)),
                    );
                }
                PAGES_ON_THIS_THREAD.with(|pages| pages.set(pages.get() - 1));
                Ok::<_, NativeError>(index)
            },
            6,
            3,
        )
        .unwrap();

        assert_eq!(run, (0..32).collect::<Vec<_>>());
        assert_eq!(
            deepest.load(Ordering::Acquire),
            1,
            "a page started on a thread that was still inside another page"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn page_dispatcher_cancels_admission_and_settles_active_failures_in_order() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-page-dispatcher-failure-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = scheduler_test_manifest(&dir, 5);
        assert_eq!(
            page_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap(),
            2
        );

        let live = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Mutex::new(Vec::new()));
        let error = run_regular_page_jobs(
            &manifest,
            &NEVER_CANCELED,
            {
                let live = Arc::clone(&live);
                let started = Arc::clone(&started);
                move |(index, _)| {
                    live.fetch_add(1, Ordering::AcqRel);
                    started.lock().unwrap().push(index);
                    if index == 0 {
                        // Page one fails first in wall-clock time, while page zero
                        // remains an earlier submitted failure. The dispatcher
                        // must cancel page admission immediately, drain both
                        // active jobs, and retain the ordered error contract.
                        thread::sleep(Duration::from_millis(100));
                        live.fetch_sub(1, Ordering::AcqRel);
                        return Err(NativeError::new(
                            NativeErrorCode::NativeFailure,
                            "page 0 failed",
                        ));
                    }
                    if index == 1 {
                        live.fetch_sub(1, Ordering::AcqRel);
                        return Err(NativeError::new(
                            NativeErrorCode::NativeFailure,
                            "page 1 failed",
                        ));
                    }
                    live.fetch_sub(1, Ordering::AcqRel);
                    Ok(index)
                }
            },
            2,
            2,
        )
        .unwrap_err();

        assert!(error.to_string().contains("page 0 failed"));
        assert!(started.lock().unwrap().iter().all(|&index| index < 2));
        assert_eq!(live.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn page_dispatcher_settles_active_jobs_before_resuming_a_panic() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-page-dispatcher-panic-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = scheduler_test_manifest(&dir, 5);
        assert_eq!(
            page_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap(),
            2
        );

        let live = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Mutex::new(Vec::new()));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
            let live = Arc::clone(&live);
            let started = Arc::clone(&started);
            move || {
                let _ = run_regular_page_jobs(
                    &manifest,
                    &NEVER_CANCELED,
                    move |(index, _)| {
                        live.fetch_add(1, Ordering::AcqRel);
                        started.lock().unwrap().push(index);
                        if index == 0 {
                            live.fetch_sub(1, Ordering::AcqRel);
                            panic!("page 0 panicked");
                        }
                        thread::sleep(Duration::from_millis(50));
                        live.fetch_sub(1, Ordering::AcqRel);
                        Ok::<_, NativeError>(index)
                    },
                    2,
                    2,
                );
            }
        }));

        let payload = panic.expect_err("dispatcher swallowed a page panic");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"page 0 panicked"));
        assert!(started.lock().unwrap().iter().all(|&index| index < 2));
        assert_eq!(live.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn peak_page_estimate_tracks_measured_resident_high_water() {
        // Reference document, 2119x3204 gray page, 32-page Bw batch at five
        // workers, measured peak RSS 1.60 GB (audit-jul-25 U22 / SCP3). The
        // sizing model is cache budget plus one peak page per worker; it has to
        // land within +/-25 % of that or the worker budget admits threads the
        // host cannot hold.
        const MEASURED_PEAK_BYTES: f64 = 1.60e9;
        let modelled = cache_budget_bytes(PlanningOperation::Render, None) as f64
            + 5.0
                * estimate_peak_page_bytes(2119, 3204, PlanningOperation::Render, OutputMode::Bw)
                    as f64;
        let ratio = modelled / MEASURED_PEAK_BYTES;
        assert!(
            (0.75..=1.25).contains(&ratio),
            "modelled {modelled:.0} B is {ratio:.2}x the measured 1.60 GB peak",
        );
    }

    #[test]
    fn enlarged_bw_leaves_are_charged_to_the_render_that_holds_them() {
        let view = |dpi: Option<f64>| CleanupOptionsView {
            max_pixels: 1_000_000_000,
            max_dimension: 100_000,
            output_mode: OutputMode::Bw,
            source_has_bilevel_layer: false,
            thickness: 0,
            margins_px: (0.0, 0.0),
            bilevel_enlargement_dpi: dpi,
        };
        // Measured on 02 Whish (4,284 x 3,112 at 300 dpi): its enlarged leaves
        // raised peak RSS by 551 MB on four threads. Both leaves at once are
        // charged at the leaf budget each.
        let whish =
            enlarged_leaves_peak_bytes(4_284, 3_112, PlanningOperation::Render, &view(Some(300.0)));
        assert!(
            whish
                <= 2 * crate::engine::render_plan::BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS
                    * BILEVEL_ENLARGEMENT_PEAK_BYTES_PER_PIXEL
        );
        assert!(whish >= 551_000_000);
        // An 8,500 x 4,000 sheet at 300 dpi can still enlarge a leaf to 24 MP
        // via an off-center split or a content crop, so it charges both caps.
        assert_eq!(
            enlarged_leaves_peak_bytes(8_500, 4_000, PlanningOperation::Render, &view(Some(300.0))),
            2 * crate::engine::render_plan::BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS
                * BILEVEL_ENLARGEMENT_PEAK_BYTES_PER_PIXEL
        );
        // Added margins expand a small sheet's enlarged peak estimate.
        let unpadded =
            enlarged_leaves_peak_bytes(1_000, 1_000, PlanningOperation::Render, &view(Some(200.0)));
        let padded = enlarged_leaves_peak_bytes(
            1_000,
            1_000,
            PlanningOperation::Render,
            &CleanupOptionsView {
                margins_px: (200.0, 200.0),
                ..view(Some(200.0))
            },
        );
        assert!(padded > unpadded);
        // Гранде p01 (2,244 x 1,732 at 200 dpi) triples both axes.
        assert_eq!(
            enlarged_leaves_peak_bytes(2_244, 1_732, PlanningOperation::Render, &view(Some(200.0))),
            2 * (3_366 * 5_196) * BILEVEL_ENLARGEMENT_PEAK_BYTES_PER_PIXEL
        );
        for (operation, dpi) in [
            (PlanningOperation::Analyze, Some(200.0)),
            (PlanningOperation::Render, None),
            (PlanningOperation::Render, Some(600.0)),
        ] {
            assert_eq!(
                enlarged_leaves_peak_bytes(2_244, 1_732, operation, &view(dpi)),
                0
            );
        }
    }

    #[test]
    fn colour_and_analysis_work_never_budget_less_memory_than_a_gray_render() {
        for (width, height) in [(100, 50), (2_000, 1_500)] {
            let gray =
                estimate_peak_page_bytes(width, height, PlanningOperation::Render, OutputMode::Bw);
            assert!(
                gray >= (width * height) as u64,
                "a page needs at least its own pixels"
            );
            for (operation, mode) in [
                (PlanningOperation::Render, OutputMode::Color),
                (PlanningOperation::Render, OutputMode::Auto),
                (PlanningOperation::Analyze, OutputMode::Bw),
            ] {
                let estimate = estimate_peak_page_bytes(width, height, operation, mode);
                assert!(
                    estimate > gray,
                    "{operation:?} {mode:?}: {estimate} <= {gray}"
                );
            }
        }
    }

    #[test]
    fn manifest_worker_sizing_applies_the_decode_policy() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-decode-policy-sizing-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(100, 50, 240)).unwrap(),
        )
        .unwrap();
        let manifest = |operation, output_mode| {
            typed_manifest_with(
                operation,
                Some(2_000_000),
                (0..2)
                    .map(|source_page_index| {
                        typed_page(input.clone(), source_page_index, output_mode)
                    })
                    .collect(),
            )
        };

        assert_eq!(
            manifest_worker_threads_on(
                &manifest(PlanningOperation::Render, OutputMode::Bw),
                TEST_PARALLELISM
            )
            .unwrap(),
            2
        );
        assert_eq!(
            manifest_worker_threads_on(
                &manifest(PlanningOperation::Analyze, OutputMode::Bw),
                TEST_PARALLELISM
            )
            .unwrap(),
            1
        );
        assert_eq!(
            manifest_worker_threads_on(
                &manifest(PlanningOperation::Render, OutputMode::Auto),
                TEST_PARALLELISM
            )
            .unwrap(),
            1
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn worker_sizing_follows_the_host_memory_the_manifest_reports() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-worker-sizing-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(2_000, 1_500, 240)).unwrap(),
        )
        .unwrap();
        let manifest = |host_memory_bytes| {
            typed_manifest_with(
                PlanningOperation::Render,
                host_memory_bytes,
                (0..8)
                    .map(|index| typed_page(input.clone(), index, OutputMode::Bw))
                    .collect(),
            )
        };
        let constrained =
            manifest_worker_threads_on(&manifest(Some(64 * 1024 * 1024)), TEST_PARALLELISM)
                .unwrap();
        let roomy =
            manifest_worker_threads_on(&manifest(Some(32 * 1024 * 1024 * 1024)), TEST_PARALLELISM)
                .unwrap();

        assert_eq!(constrained, 1);
        assert!(
            roomy > constrained,
            "a roomy host must not be sized like a 64 MiB one (roomy={roomy})"
        );
        assert_eq!(
            manifest_worker_threads_on(&manifest(None), TEST_PARALLELISM).unwrap(),
            manifest_worker_threads_on(
                &manifest(Some(FALLBACK_SYSTEM_MEMORY_BYTES)),
                TEST_PARALLELISM
            )
            .unwrap()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn processing_worker_threads_respects_explicit_and_env_caps() {
        // Explicit --max-threads caps below host width and wins over RAYON_NUM_THREADS.
        assert_eq!(processing_worker_threads_for_host(15, Some(5), Some(12)), 5);
        assert_eq!(processing_worker_threads_for_host(15, Some(1), Some(8)), 1);
        // Explicit limit above host limit never oversubscribes the host.
        assert_eq!(processing_worker_threads_for_host(7, Some(16), None), 7);
        // Absent explicit limit falls back to RAYON_NUM_THREADS capped by host.
        assert_eq!(processing_worker_threads_for_host(15, None, Some(4)), 4);
        assert_eq!(processing_worker_threads_for_host(7, None, Some(12)), 7);
        // Neither explicit nor env limit keeps host_worker_threads().
        assert_eq!(processing_worker_threads_for_host(15, None, None), 15);
        assert_eq!(processing_worker_threads_for_host(1, Some(0), None), 1);
    }

    #[test]
    fn explicit_processing_thread_cap_bounds_rayon_pool_width_and_parallelism() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-capped-pool-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(32, 32, 240)).unwrap(),
        )
        .unwrap();
        let manifest = TypedTestManifest {
            operation: PlanningOperation::Render,
            host_memory_bytes: Some(32 * 1024 * 1024 * 1024),
            staged_input_window: None,
            staged_input_peak_pixels: None,
            pages: (0..6)
                .map(|index| PageDescriptor {
                    input_path: input.clone(),
                    source_page_index: index,
                    options: CleanupOptionsView {
                        max_pixels: 45_000_000,
                        max_dimension: 40_000,
                        output_mode: OutputMode::Bw,
                        source_has_bilevel_layer: false,
                        thickness: 0,
                        margins_px: (0.0, 0.0),
                        bilevel_enlargement_dpi: None,
                    },
                    trusted_foreground_mask_path: None,
                    trusted_mrc_background_path: None,
                })
                .collect(),
        };

        let processing_cap = 2;
        let worker_threads = page_worker_threads_with_limit(&manifest, processing_cap).unwrap();
        assert_eq!(worker_threads, processing_cap);
        assert_eq!(page_pool_sizes(worker_threads, processing_cap), vec![1, 1]);

        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let max_pool_threads = AtomicUsize::new(0);
        let canceled = AtomicBool::new(false);
        let completed = run_regular_page_jobs(
            &manifest,
            &canceled,
            |(index, _)| {
                let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(current, Ordering::AcqRel);
                max_pool_threads.fetch_max(rayon::current_num_threads(), Ordering::AcqRel);
                thread::sleep(std::time::Duration::from_millis(10));
                active.fetch_sub(1, Ordering::AcqRel);
                Ok(index)
            },
            worker_threads,
            processing_cap,
        )
        .unwrap();

        assert_eq!(completed, vec![0, 1, 2, 3, 4, 5]);
        assert!(peak.load(Ordering::Acquire) <= processing_cap);
        assert_eq!(max_pool_threads.load(Ordering::Acquire), 1);

        let _ = fs::remove_dir_all(dir);
    }
}
#[cfg(test)]
mod moved_tests {
    use super::*;
    use crate::protocol::manifest_v3::{
        AnalysisPurpose, CanvasScope, ManifestV3, Operation, Page, PageOutput, RenderMode, VERSION,
    };
    use crate::CleanupOptions;
    use scan_primitives::GrayImage;
    use std::fs;

    #[test]
    fn analyze_workers_ignore_duplicate_unused_render_outputs() {
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-analyze-output-contract-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let input = dir.join("page.png");
        fs::write(
            &input,
            crate::io::png::encode_gray(&GrayImage::new(100, 50, 240)).unwrap(),
        )
        .unwrap();
        let duplicate_output = PageOutput {
            output_path: dir.join("unused.png"),
            metadata_path: dir.join("unused-output.json"),
            bilevel_output_path: None,
            background_output_path: None,
            foreground_mask_output_path: None,
            foreground_alpha_output_path: None,
            picture_mask_output_path: None,
            tone_preservation_alpha_output_path: None,
        };
        let manifest = ManifestV3 {
            version: VERSION,
            operation: Operation::Analyze,
            analysis_purpose: AnalysisPurpose::Classification,
            render_mode: RenderMode::Preview,
            canvas_scope: CanvasScope::Page,
            document_canvas: None,
            host_memory_bytes: Some(32 * 1024 * 1024 * 1024),
            staged_input_window: None,
            staged_input_peak_pixels: None,
            ink_calibration_pages: None,
            document_ink_prior: None,
            pages: (0..2)
                .map(|index| Page {
                    input_path: input.clone(),
                    analysis_input_path: None,
                    analysis_dpi: None,
                    trusted_foreground_mask_path: None,
                    trusted_mrc_background_path: None,
                    source_page_index: index,
                    page_metadata_path: dir.join(format!("page-{index}.json")),
                    options: CleanupOptions::default(),
                    document_prior: None,
                    detail_render_plan: None,
                    pdf_page: None,
                    alternate_input_path: None,
                    alternate_view: None,
                    outputs: vec![duplicate_output.clone()],
                })
                .collect(),
        };

        // Analyze does not publish PageOutput destinations. Validation accepts
        // the duplicated unused values, while the worker bound still follows
        // the memory-derived page limit instead of a destination scan.
        manifest.validate().unwrap();
        assert_eq!(
            page_worker_threads_on(&manifest, TEST_PARALLELISM).unwrap(),
            2
        );
        let _ = fs::remove_dir_all(dir);
    }
}
