//! Ordered parallel batch runner bounded by decoded working-set bytes.
//!
//! Each item is prepared on the calling thread, optionally processed in
//! parallel across up to `max_workers` threads while keeping the aggregate
//! decoded weight within `budget_bytes`, and finished on the calling thread in
//! exact input order (allowing checkpoints and progress/cancellation between
//! items). A worker limit of 1 — or a `wasm` build without `rayon` — takes the
//! exact same single-item sequential path, eliminating duplicate loops.

use std::collections::VecDeque;

/// Default host memory allowance (MiB) when the host did not report one.
pub const DEFAULT_MEMORY_MB: usize = 2048;

/// Memory reserved for the source, writer, and process overhead (MiB).
pub const MEMORY_RESERVE_MB: usize = 256;

/// Memory budgeted per concurrent page worker (MiB).
pub const MEMORY_PER_WORKER_MB: usize = 384;

/// Maximum concurrent items in one ordered batch.
pub const MAX_BATCH_WORKERS: usize = 8;

/// Single native owner of the worker-count formula from host cores and memory allowance.
pub fn worker_count(cores: usize, memory_mb: Option<usize>) -> usize {
    let memory = memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
    cores
        .min(memory.saturating_sub(MEMORY_RESERVE_MB) / MEMORY_PER_WORKER_MB)
        .clamp(1, crate::MAX_WORKER_THREADS)
}

/// Bounds a job's sustained `max_workers` ceiling by live available host RAM
/// so a short free-memory dip throttles new page admissions down to 1 worker
/// while the dip lasts and recovers automatically once memory returns.
pub fn live_worker_count(max_workers: usize, available_mb: Option<usize>) -> usize {
    let ceiling = max_workers.clamp(1, crate::MAX_WORKER_THREADS);
    match available_mb {
        Some(avail) => worker_count(ceiling, Some(avail)).min(ceiling),
        None => ceiling,
    }
}

/// Bounds a job's sustained `max_workers` ceiling by live available host RAM,
/// treating a successful `Some(0)` reading as the smallest allowance (`1`) and
/// keeping `last_known` only when the OS memory query failed (`None`).
pub fn live_worker_count_or_keep(
    max_workers: usize,
    available_mb: Option<usize>,
    last_known: usize,
) -> usize {
    let ceiling = max_workers.clamp(1, crate::MAX_WORKER_THREADS);
    match available_mb {
        Some(avail) => worker_count(ceiling, Some(avail)).min(ceiling),
        None => last_known.clamp(1, ceiling),
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_meminfo_available_bytes(
    meminfo: &str,
    cgroup_max: Option<&str>,
    cgroup_cur: Option<&str>,
) -> Option<u64> {
    let line = meminfo
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))
        .or_else(|| meminfo.lines().find(|line| line.starts_with("MemFree:")))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    let mut avail_bytes = kib.saturating_mul(1024);
    if let (Some(max_raw), Some(cur_raw)) = (cgroup_max, cgroup_cur) {
        if let (Ok(max), Ok(cur)) = (max_raw.trim().parse::<u64>(), cur_raw.trim().parse::<u64>()) {
            avail_bytes = avail_bytes.min(max.saturating_sub(cur));
        }
    }
    Some(avail_bytes)
}

#[cfg(any(target_os = "macos", test))]
fn macos_available_memory_bytes(
    page_size: Option<u64>,
    free_pages: Option<u64>,
    external_pages: Option<u64>,
    purgeable_pages: Option<u64>,
) -> Option<u64> {
    let page_size = page_size.filter(|&p| p > 0)?;
    let pages = free_pages?
        .saturating_add(external_pages.unwrap_or(0))
        .saturating_add(purgeable_pages.unwrap_or(0));
    Some(pages.saturating_mul(page_size))
}

#[cfg(any(windows, test))]
fn windows_available_memory_bytes(ok: bool, avail_phys: u64) -> Option<u64> {
    ok.then_some(avail_phys)
}

/// Live available physical memory in MiB, used to adapt per-page worker
/// admission mid-job without relying on a stale start-of-job snapshot.
///
/// A successful reading of 0 bytes free returns `Some(0)`; `None` is reserved
/// for a genuinely failed or unsupported OS query.
pub fn host_available_memory_mb() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let cgroup_max = std::fs::read_to_string("/sys/fs/cgroup/memory.max").ok();
        let cgroup_cur = std::fs::read_to_string("/sys/fs/cgroup/memory.current").ok();
        let avail_bytes = parse_linux_meminfo_available_bytes(
            &text,
            cgroup_max.as_deref(),
            cgroup_cur.as_deref(),
        )?;
        usize::try_from(avail_bytes >> 20).ok()
    }
    #[cfg(target_os = "macos")]
    {
        fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
            let mut val: u64 = 0;
            let mut size = std::mem::size_of::<u64>();
            // SAFETY: valid NUL-terminated sysctl name and out-buffer of `size` bytes.
            let status = unsafe {
                libc::sysctlbyname(
                    name.as_ptr(),
                    (&mut val as *mut u64).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (status == 0).then_some(val)
        }
        fn sysctl_u32(name: &std::ffi::CStr) -> Option<u64> {
            let mut val: u32 = 0;
            let mut size = std::mem::size_of::<u32>();
            // SAFETY: valid NUL-terminated sysctl name and out-buffer of `size` bytes.
            let status = unsafe {
                libc::sysctlbyname(
                    name.as_ptr(),
                    (&mut val as *mut u32).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (status == 0).then_some(u64::from(val))
        }
        let bytes = macos_available_memory_bytes(
            sysctl_u64(c"hw.pagesize"),
            sysctl_u32(c"vm.page_free_count"),
            sysctl_u32(c"vm.page_pageable_external_count"),
            sysctl_u32(c"vm.page_purgeable_count"),
        )?;
        usize::try_from(bytes >> 20).ok()
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            length: u32,
            memory_load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page_file: u64,
            avail_page_file: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        }
        // SAFETY: `MemoryStatusEx` matches Win32 `MEMORYSTATUSEX` with `length` set.
        let mut status: MemoryStatusEx = unsafe { std::mem::zeroed() };
        status.length = std::mem::size_of::<MemoryStatusEx>() as u32;
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
        let bytes = windows_available_memory_bytes(ok, status.avail_phys)?;
        usize::try_from(bytes >> 20).ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Aggregate decoded working-set budget (bytes, `pixels * channels`) allowed
/// concurrently inside one ordered parallel batch for a host's `memory_mb`.
///
/// Reserves 256 MiB for process/source/writer overhead and budgets 1/4 of the
/// remainder for raw decoded rasters (so decoded + encoder/filter working sets
/// stay well within `memory_mb`). Heavy items whose own weight exceeds this
/// budget still run safely, alone.
pub fn decoded_batch_budget(memory_mb: Option<usize>) -> u64 {
    let memory_mb = memory_mb.unwrap_or(DEFAULT_MEMORY_MB) as u64;
    let usable_mb = memory_mb.saturating_sub(MEMORY_RESERVE_MB as u64) / 4;
    usable_mb.max(64) * 1024 * 1024
}

/// Outcome of preparing one input item on the calling thread.
pub enum BatchStep<W, R> {
    /// Needs CPU work (may run in parallel when `max_workers > 1` and budget
    /// allows). `weight` is the estimated decoded byte size (`pixels * channels`).
    Work { input: W, weight: u64 },
    /// Already completed on the calling thread (e.g. restored checkpoint or
    /// skipped/streaming item); delivered to `finish` in exact input order.
    Ready(R),
}

/// Result delivered to `finish` on the calling thread in exact input order.
pub enum BatchOutput<O, R> {
    Worked(O),
    Ready(R),
}

/// Prepare items on the calling thread, run `work` in parallel batches bounded
/// by both `max_workers` and `budget_bytes` (decoded bytes), and call `finish`
/// in exact input order.
///
/// `work` receives `(input, in_parallel)` where `in_parallel` is `true` only
/// when 2 or more items are executing concurrently in a rayon wave (so callers
/// can avoid nested thread oversubscription while still using inner workers
/// when a single heavy item runs alone).
///
/// An item whose `weight >= budget_bytes` always runs alone. Returning `Err`
/// from `prepare`, `work`, or `finish` stops remaining unstarted work and does
/// not prepare subsequent batches.
pub fn run_ordered_batch<I, W, R, O, E, EW>(
    items: impl IntoIterator<Item = I>,
    max_workers: usize,
    budget_bytes: u64,
    mut prepare: impl FnMut(I) -> Result<BatchStep<W, R>, E>,
    work: impl Fn(W, bool) -> Result<O, EW> + Sync,
    mut finish: impl FnMut(BatchOutput<O, R>) -> Result<(), E>,
) -> Result<(), E>
where
    W: Send,
    O: Send,
    EW: Send,
    E: From<EW>,
{
    #[cfg(target_family = "wasm")]
    let max_workers = {
        let _ = max_workers;
        1usize
    };
    #[cfg(not(target_family = "wasm"))]
    let max_workers = max_workers.clamp(1, MAX_BATCH_WORKERS);

    let mut order: Vec<bool> = Vec::with_capacity(max_workers);
    let mut work_items: Vec<W> = Vec::with_capacity(max_workers);
    let mut ready_items: VecDeque<R> = VecDeque::new();
    let mut batch_weight: u64 = 0;

    let mut flush = |order: &mut Vec<bool>,
                     work_items: &mut Vec<W>,
                     ready_items: &mut VecDeque<R>,
                     batch_weight: &mut u64|
     -> Result<(), E> {
        if order.is_empty() {
            return Ok(());
        }
        *batch_weight = 0;
        let items = std::mem::take(work_items);
        if items.len() <= 1 {
            let mut single = items.into_iter();
            for is_work in order.drain(..) {
                if !is_work {
                    let ready = ready_items.pop_front().expect("ready slot");
                    finish(BatchOutput::Ready(ready))?;
                } else {
                    let input = single.next().expect("work slot");
                    let out = work(input, false)?;
                    finish(BatchOutput::Worked(out))?;
                }
            }
            return Ok(());
        }

        #[cfg(not(target_family = "wasm"))]
        {
            use rayon::prelude::*;
            use std::sync::atomic::{AtomicBool, Ordering};

            let aborted = AtomicBool::new(false);
            let mut outputs: VecDeque<Option<Result<O, EW>>> = items
                .into_par_iter()
                .map(|input| {
                    if aborted.load(Ordering::Relaxed) {
                        return None;
                    }
                    let res = work(input, true);
                    if res.is_err() {
                        aborted.store(true, Ordering::Relaxed);
                    }
                    Some(res)
                })
                .collect();

            for is_work in order.drain(..) {
                if !is_work {
                    let ready = ready_items.pop_front().expect("ready slot");
                    finish(BatchOutput::Ready(ready))?;
                    continue;
                }
                match outputs.pop_front().expect("work output slot") {
                    Some(Ok(out)) => finish(BatchOutput::Worked(out))?,
                    Some(Err(err)) => return Err(err.into()),
                    None => {
                        if let Some(err) = outputs.into_iter().flatten().find_map(Result::err) {
                            return Err(err.into());
                        }
                        unreachable!("aborted parallel batch had no recorded error");
                    }
                }
            }
            Ok(())
        }
        #[cfg(target_family = "wasm")]
        {
            unreachable!("wasm enforces max_workers == 1")
        }
    };

    for item in items {
        match prepare(item)? {
            BatchStep::Ready(ready) => {
                order.push(false);
                ready_items.push_back(ready);
                if work_items.is_empty() {
                    flush(
                        &mut order,
                        &mut work_items,
                        &mut ready_items,
                        &mut batch_weight,
                    )?;
                }
            }
            BatchStep::Work { input, weight } => {
                if !work_items.is_empty()
                    && (work_items.len() >= max_workers
                        || batch_weight.saturating_add(weight) > budget_bytes)
                {
                    flush(
                        &mut order,
                        &mut work_items,
                        &mut ready_items,
                        &mut batch_weight,
                    )?;
                }
                order.push(true);
                work_items.push(input);
                batch_weight = batch_weight.saturating_add(weight);
                if work_items.len() >= max_workers || batch_weight >= budget_bytes {
                    flush(
                        &mut order,
                        &mut work_items,
                        &mut ready_items,
                        &mut batch_weight,
                    )?;
                }
            }
        }
    }
    flush(
        &mut order,
        &mut work_items,
        &mut ready_items,
        &mut batch_weight,
    )
}

#[cfg(all(test, not(target_family = "wasm")))]
std::thread_local! {
    static ON_WORKER_ERROR_RECORDED: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Prepare items on the calling thread, run `work` continuously across a
/// dynamic pool of worker threads without wave barriers (so fast items keep
/// moving behind a slow straggler), and deliver outputs to `finish` on the
/// calling thread in exact input order.
///
/// - Polls `max_workers()` before admitting each item and whenever backpressure
///   waits for in-flight work.
/// - Bounds active working-set weight to `budget_bytes`. An item whose own
///   `weight >= budget_bytes` drains active work and runs alone on the calling
///   thread with `in_parallel = false` inside a private pool sized to `limit`.
/// - Bounds completed outputs waiting behind a slow earlier item by both
///   `output_bytes(&o) <= (budget_bytes / 4).max(1)` and slot count
///   `in_flight + buffered < (limit * 4).max(2)`.
/// - On native builds, each parallel worker thread runs inside a private
///   1-thread Rayon pool so nested `par_iter()` calls stay bounded to the
///   worker's single slot instead of spawning threads on the global Rayon pool.
#[allow(clippy::too_many_arguments)]
pub fn run_ordered_stream<I, W, R, O, E, EW>(
    items: impl IntoIterator<Item = I>,
    mut max_workers: impl FnMut() -> usize,
    budget_bytes: u64,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut prepare: impl FnMut(I) -> Result<BatchStep<W, R>, E>,
    work: impl Fn(W, bool) -> Result<O, EW> + Sync,
    output_bytes: impl Fn(&O) -> u64,
    mut finish: impl FnMut(BatchOutput<O, R>) -> Result<(), E>,
) -> Result<(), E>
where
    W: Send,
    O: Send,
    EW: Send,
    E: From<EW>,
{
    #[cfg(target_family = "wasm")]
    {
        let _ = (budget_bytes, cancel, &output_bytes);
        for item in items {
            let _ = max_workers();
            match prepare(item)? {
                BatchStep::Ready(ready) => finish(BatchOutput::Ready(ready))?,
                BatchStep::Work { input, .. } => {
                    let out = work(input, false)?;
                    finish(BatchOutput::Worked(out))?;
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        use std::{
            collections::BTreeMap,
            sync::{atomic::Ordering, mpsc, Condvar, Mutex},
        };

        struct WorkQueue<W> {
            pending: VecDeque<(usize, W)>,
            closed: bool,
            aborted: bool,
        }

        enum DoneMsg<O, EW> {
            Finished { seq: usize, result: Result<O, EW> },
            Skipped { seq: usize },
            Panicked { seq: usize },
        }

        enum Pending<O, R, EW> {
            Ready(R),
            Worked(Result<O, EW>),
            Skipped,
        }

        struct PanicGuard<'a, W, O, EW> {
            seq: usize,
            armed: bool,
            queue: &'a (Mutex<WorkQueue<W>>, Condvar),
            done_tx: &'a mpsc::Sender<DoneMsg<O, EW>>,
        }

        impl<W, O, EW> Drop for PanicGuard<'_, W, O, EW> {
            fn drop(&mut self) {
                if self.armed {
                    let (lock, cv) = self.queue;
                    if let Ok(mut q) = lock.lock() {
                        q.aborted = true;
                        q.closed = true;
                        cv.notify_all();
                    }
                    let _ = self.done_tx.send(DoneMsg::Panicked { seq: self.seq });
                }
            }
        }

        struct ScopeShutdown<'a, W> {
            queue: &'a (Mutex<WorkQueue<W>>, Condvar),
            abort_on_drop: bool,
        }

        impl<W> Drop for ScopeShutdown<'_, W> {
            fn drop(&mut self) {
                let (lock, cv) = self.queue;
                if let Ok(mut q) = lock.lock() {
                    if self.abort_on_drop {
                        q.aborted = true;
                    }
                    q.closed = true;
                    cv.notify_all();
                }
            }
        }

        let max_output_buffer = (budget_bytes / 4).max(1);
        let queue = (
            Mutex::new(WorkQueue::<W> {
                pending: VecDeque::new(),
                closed: false,
                aborted: false,
            }),
            Condvar::new(),
        );
        let (done_tx, done_rx) = mpsc::channel::<DoneMsg<O, EW>>();
        let mut solo_pool: Option<(usize, rayon::ThreadPool)> = None;

        let run_solo = |solo_pool: &mut Option<(usize, rayon::ThreadPool)>,
                        threads: usize,
                        input: W|
         -> Result<O, EW> {
            let threads = threads.clamp(1, MAX_BATCH_WORKERS);
            let need_new = solo_pool.as_ref().is_none_or(|(n, _)| *n != threads);
            if need_new {
                *solo_pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .thread_name(|i| format!("evb-solo-{i}"))
                    .build()
                    .ok()
                    .map(|pool| (threads, pool));
            }
            if let Some((_, pool)) = solo_pool.as_ref() {
                pool.install(|| work(input, false))
            } else {
                work(input, false)
            }
        };

        std::thread::scope(|scope| {
            let mut shutdown = ScopeShutdown {
                queue: &queue,
                abort_on_drop: true,
            };
            let mut spawned_workers = 0usize;
            let mut next_seq = 0usize;
            let mut next_finish_seq = 0usize;
            let mut in_flight: BTreeMap<usize, u64> = BTreeMap::new();
            let mut in_flight_weight: u64 = 0;
            let mut done_buf: BTreeMap<usize, (Pending<O, R, EW>, u64)> = BTreeMap::new();
            let mut buffered_bytes: u64 = 0;
            let mut worker_panicked = false;
            let mut worker_errored = false;

            let record_done = |msg: DoneMsg<O, EW>,
                               in_flight: &mut BTreeMap<usize, u64>,
                               in_flight_weight: &mut u64,
                               done_buf: &mut BTreeMap<usize, (Pending<O, R, EW>, u64)>,
                               buffered_bytes: &mut u64,
                               worker_panicked: &mut bool,
                               worker_errored: &mut bool| {
                match msg {
                    DoneMsg::Finished { seq, result } => {
                        if let Some(weight) = in_flight.remove(&seq) {
                            *in_flight_weight = in_flight_weight.saturating_sub(weight);
                        }
                        let bytes = match &result {
                            Ok(out) => output_bytes(out),
                            Err(_) => {
                                *worker_errored = true;
                                #[cfg(test)]
                                ON_WORKER_ERROR_RECORDED.with(|hook| {
                                    if let Some(cb) = hook.borrow_mut().as_mut() {
                                        cb();
                                    }
                                });
                                0
                            }
                        };
                        *buffered_bytes = buffered_bytes.saturating_add(bytes);
                        done_buf.insert(seq, (Pending::Worked(result), bytes));
                    }
                    DoneMsg::Skipped { seq } => {
                        if let Some(weight) = in_flight.remove(&seq) {
                            *in_flight_weight = in_flight_weight.saturating_sub(weight);
                        }
                        done_buf.insert(seq, (Pending::Skipped, 0));
                    }
                    DoneMsg::Panicked { seq } => {
                        if let Some(weight) = in_flight.remove(&seq) {
                            *in_flight_weight = in_flight_weight.saturating_sub(weight);
                        }
                        *worker_panicked = true;
                    }
                }
            };

            let flush_ready = |next_finish_seq: &mut usize,
                               in_flight: &mut BTreeMap<usize, u64>,
                               in_flight_weight: &mut u64,
                               done_buf: &mut BTreeMap<usize, (Pending<O, R, EW>, u64)>,
                               buffered_bytes: &mut u64,
                               worker_panicked: &mut bool,
                               worker_errored: &mut bool,
                               finish: &mut dyn FnMut(BatchOutput<O, R>) -> Result<(), E>|
             -> Result<(), E> {
                while let Some((entry, bytes)) = done_buf.remove(next_finish_seq) {
                    *buffered_bytes = buffered_bytes.saturating_sub(bytes);
                    *next_finish_seq += 1;
                    match entry {
                        Pending::Ready(ready) => finish(BatchOutput::Ready(ready))?,
                        Pending::Worked(Ok(out)) => finish(BatchOutput::Worked(out))?,
                        Pending::Worked(Err(err)) => return Err(err.into()),
                        Pending::Skipped => {
                            // Drain remaining in-flight tasks so we always surface the
                            // earliest error that triggered the abort.
                            while !in_flight.is_empty() && !*worker_panicked {
                                match done_rx.recv() {
                                    Ok(msg) => record_done(
                                        msg,
                                        in_flight,
                                        in_flight_weight,
                                        done_buf,
                                        buffered_bytes,
                                        worker_panicked,
                                        worker_errored,
                                    ),
                                    Err(_) => break,
                                }
                            }
                            for (_, (pending, _)) in std::mem::take(done_buf) {
                                if let Pending::Worked(Err(err)) = pending {
                                    return Err(err.into());
                                }
                            }
                            return Ok(());
                        }
                    }
                }
                Ok(())
            };

            let drain_nonblocking = |next_finish_seq: &mut usize,
                                     in_flight: &mut BTreeMap<usize, u64>,
                                     in_flight_weight: &mut u64,
                                     done_buf: &mut BTreeMap<usize, (Pending<O, R, EW>, u64)>,
                                     buffered_bytes: &mut u64,
                                     worker_panicked: &mut bool,
                                     worker_errored: &mut bool,
                                     finish: &mut dyn FnMut(BatchOutput<O, R>) -> Result<(), E>|
             -> Result<(), E> {
                while let Ok(msg) = done_rx.try_recv() {
                    record_done(
                        msg,
                        in_flight,
                        in_flight_weight,
                        done_buf,
                        buffered_bytes,
                        worker_panicked,
                        worker_errored,
                    );
                }
                flush_ready(
                    next_finish_seq,
                    in_flight,
                    in_flight_weight,
                    done_buf,
                    buffered_bytes,
                    worker_panicked,
                    worker_errored,
                    finish,
                )
            };

            let wait_one_done = |next_finish_seq: &mut usize,
                                 in_flight: &mut BTreeMap<usize, u64>,
                                 in_flight_weight: &mut u64,
                                 done_buf: &mut BTreeMap<usize, (Pending<O, R, EW>, u64)>,
                                 buffered_bytes: &mut u64,
                                 worker_panicked: &mut bool,
                                 worker_errored: &mut bool,
                                 finish: &mut dyn FnMut(BatchOutput<O, R>) -> Result<(), E>|
             -> Result<(), E> {
                if let Ok(msg) = done_rx.recv() {
                    record_done(
                        msg,
                        in_flight,
                        in_flight_weight,
                        done_buf,
                        buffered_bytes,
                        worker_panicked,
                        worker_errored,
                    );
                }
                drain_nonblocking(
                    next_finish_seq,
                    in_flight,
                    in_flight_weight,
                    done_buf,
                    buffered_bytes,
                    worker_panicked,
                    worker_errored,
                    finish,
                )
            };

            let mut iter = items.into_iter().peekable();
            'admit: while let Some(item) = iter.next() {
                // Before preparing the next item, wait while the worker pool is full,
                // throttled down to 1, over working-set budget, or over output buffer cap.
                loop {
                    drain_nonblocking(
                        &mut next_finish_seq,
                        &mut in_flight,
                        &mut in_flight_weight,
                        &mut done_buf,
                        &mut buffered_bytes,
                        &mut worker_panicked,
                        &mut worker_errored,
                        &mut finish,
                    )?;
                    if worker_panicked {
                        return Ok(());
                    }
                    if worker_errored {
                        break 'admit;
                    }
                    let limit = max_workers().clamp(1, MAX_BATCH_WORKERS);
                    let max_window = (limit * 4).max(2);
                    let cancelled = cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
                    let blocked = !in_flight.is_empty()
                        && (cancelled
                            || limit == 1
                            || in_flight.len() >= limit
                            || in_flight.len() + done_buf.len() >= max_window
                            || buffered_bytes > max_output_buffer
                            || in_flight_weight >= budget_bytes);
                    if !blocked {
                        break;
                    }
                    wait_one_done(
                        &mut next_finish_seq,
                        &mut in_flight,
                        &mut in_flight_weight,
                        &mut done_buf,
                        &mut buffered_bytes,
                        &mut worker_panicked,
                        &mut worker_errored,
                        &mut finish,
                    )?;
                }

                let seq = next_seq;
                next_seq += 1;
                match prepare(item)? {
                    BatchStep::Ready(ready) => {
                        done_buf.insert(seq, (Pending::Ready(ready), 0));
                        flush_ready(
                            &mut next_finish_seq,
                            &mut in_flight,
                            &mut in_flight_weight,
                            &mut done_buf,
                            &mut buffered_bytes,
                            &mut worker_panicked,
                            &mut worker_errored,
                            &mut finish,
                        )?;
                    }
                    BatchStep::Work { input, weight } => {
                        let mut limit = max_workers().clamp(1, MAX_BATCH_WORKERS);
                        let run_alone = limit == 1
                            || weight >= budget_bytes
                            || (in_flight.is_empty() && iter.peek().is_none());
                        if run_alone {
                            while !in_flight.is_empty() && !worker_panicked {
                                wait_one_done(
                                    &mut next_finish_seq,
                                    &mut in_flight,
                                    &mut in_flight_weight,
                                    &mut done_buf,
                                    &mut buffered_bytes,
                                    &mut worker_panicked,
                                    &mut worker_errored,
                                    &mut finish,
                                )?;
                            }
                            if worker_panicked {
                                return Ok(());
                            }
                            flush_ready(
                                &mut next_finish_seq,
                                &mut in_flight,
                                &mut in_flight_weight,
                                &mut done_buf,
                                &mut buffered_bytes,
                                &mut worker_panicked,
                                &mut worker_errored,
                                &mut finish,
                            )?;
                            if worker_errored {
                                break 'admit;
                            }
                            limit = max_workers().clamp(1, MAX_BATCH_WORKERS);
                            let out = run_solo(&mut solo_pool, limit, input)?;
                            next_finish_seq += 1;
                            finish(BatchOutput::Worked(out))?;
                            continue;
                        }

                        // Wait until adding this item's weight fits inside budget_bytes
                        // (or until all in-flight items drain).
                        while !in_flight.is_empty()
                            && !worker_panicked
                            && !worker_errored
                            && (limit == 1
                                || in_flight.len() >= limit
                                || in_flight_weight.saturating_add(weight) > budget_bytes)
                        {
                            wait_one_done(
                                &mut next_finish_seq,
                                &mut in_flight,
                                &mut in_flight_weight,
                                &mut done_buf,
                                &mut buffered_bytes,
                                &mut worker_panicked,
                                &mut worker_errored,
                                &mut finish,
                            )?;
                            limit = max_workers().clamp(1, MAX_BATCH_WORKERS);
                        }
                        if worker_panicked {
                            return Ok(());
                        }
                        if worker_errored {
                            break 'admit;
                        }
                        if limit == 1 {
                            flush_ready(
                                &mut next_finish_seq,
                                &mut in_flight,
                                &mut in_flight_weight,
                                &mut done_buf,
                                &mut buffered_bytes,
                                &mut worker_panicked,
                                &mut worker_errored,
                                &mut finish,
                            )?;
                            let out = run_solo(&mut solo_pool, 1, input)?;
                            next_finish_seq += 1;
                            finish(BatchOutput::Worked(out))?;
                            continue;
                        }

                        // Lazily spawn up to `limit` worker threads, each isolated in its
                        // own 1-thread Rayon pool so nested `par_iter()` stays bounded.
                        while spawned_workers < limit {
                            let worker_idx = spawned_workers;
                            spawned_workers += 1;
                            let queue_ref = &queue;
                            let done_tx_ref = done_tx.clone();
                            let work_ref = &work;
                            scope.spawn(move || {
                                let mut thread_guard = PanicGuard {
                                    seq: usize::MAX,
                                    armed: true,
                                    queue: queue_ref,
                                    done_tx: &done_tx_ref,
                                };
                                let local_pool = rayon::ThreadPoolBuilder::new()
                                    .num_threads(1)
                                    .thread_name(move |_| format!("evb-batch-{worker_idx}"))
                                    .build()
                                    .ok();
                                let run_loop = || loop {
                                    let task = {
                                        let (lock, cv) = queue_ref;
                                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                                        loop {
                                            if let Some(item) = q.pending.pop_front() {
                                                break Some((item, q.aborted));
                                            }
                                            if q.closed {
                                                break None;
                                            }
                                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                                        }
                                    };
                                    let Some(((seq, input), already_aborted)) = task else {
                                        break;
                                    };
                                    if already_aborted {
                                        let _ = done_tx_ref.send(DoneMsg::Skipped { seq });
                                        continue;
                                    }
                                    let mut guard = PanicGuard {
                                        seq,
                                        armed: true,
                                        queue: queue_ref,
                                        done_tx: &done_tx_ref,
                                    };
                                    let result = work_ref(input, true);
                                    guard.armed = false;
                                    if result.is_err() {
                                        let (lock, cv) = queue_ref;
                                        if let Ok(mut q) = lock.lock() {
                                            q.aborted = true;
                                            cv.notify_all();
                                        }
                                    }
                                    let _ = done_tx_ref.send(DoneMsg::Finished { seq, result });
                                };
                                if let Some(pool) = local_pool {
                                    pool.install(run_loop);
                                } else {
                                    run_loop();
                                }
                                thread_guard.armed = false;
                            });
                        }

                        in_flight.insert(seq, weight);
                        in_flight_weight = in_flight_weight.saturating_add(weight);
                        {
                            let (lock, cv) = &queue;
                            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                            q.pending.push_back((seq, input));
                            cv.notify_one();
                        }
                    }
                }
            }

            while !in_flight.is_empty() && !worker_panicked {
                wait_one_done(
                    &mut next_finish_seq,
                    &mut in_flight,
                    &mut in_flight_weight,
                    &mut done_buf,
                    &mut buffered_bytes,
                    &mut worker_panicked,
                    &mut worker_errored,
                    &mut finish,
                )?;
            }
            if !worker_panicked {
                flush_ready(
                    &mut next_finish_seq,
                    &mut in_flight,
                    &mut in_flight_weight,
                    &mut done_buf,
                    &mut buffered_bytes,
                    &mut worker_panicked,
                    &mut worker_errored,
                    &mut finish,
                )?;
            }
            shutdown.abort_on_drop = false;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Condvar, Mutex,
        },
        time::Duration,
    };

    #[test]
    fn decoded_batch_budget_scales_with_memory_mb() {
        assert_eq!(decoded_batch_budget(None), 448 * 1024 * 1024);
        assert_eq!(decoded_batch_budget(Some(4096)), 960 * 1024 * 1024);
        assert_eq!(decoded_batch_budget(Some(512)), 64 * 1024 * 1024);
        assert_eq!(decoded_batch_budget(Some(128)), 64 * 1024 * 1024);
    }

    #[test]
    fn worker_count_scales_with_cores_and_memory() {
        assert_eq!(worker_count(1, Some(4096)), 1);
        assert_eq!(worker_count(4, Some(4096)), 4);
        assert_eq!(worker_count(8, None), 4);
        assert_eq!(worker_count(4, Some(512)), 1);
        assert_eq!(worker_count(32, Some(32768)), crate::MAX_WORKER_THREADS);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn stream_does_not_block_fast_items_behind_a_straggler() {
        // Item 0 blocks until items 1, 2, 3, and 4 have all completed, proving that
        // fast items keep moving across the remaining workers without a wave barrier
        // and that outputs are still delivered to `finish` in exact input order.
        let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
        let mut finished = Vec::new();
        let peak_inner_threads = Arc::new(AtomicUsize::new(0));

        run_ordered_stream(
            0usize..5,
            || 3,
            1000,
            None,
            |idx| -> Result<BatchStep<usize, ()>, String> {
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 100,
                })
            },
            |idx, in_parallel| -> Result<usize, String> {
                assert!(in_parallel);
                // Confirm nested Rayon work stays confined to this worker's 1-thread pool.
                peak_inner_threads.fetch_max(rayon::current_num_threads(), Ordering::SeqCst);

                let (lock, cv) = &*gate;
                if idx == 0 {
                    let (done, _) = cv
                        .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |done| {
                            *done < 4
                        })
                        .unwrap();
                    assert!(
                        *done >= 4,
                        "expected items 1..=4 to finish while item 0 was running, done={}",
                        *done
                    );
                } else if idx <= 4 {
                    let mut done = lock.lock().unwrap();
                    *done += 1;
                    cv.notify_all();
                }
                Ok(idx)
            },
            |_| 10,
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                finished.push(idx);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(finished, vec![0, 1, 2, 3, 4]);
        assert_eq!(
            peak_inner_threads.load(Ordering::SeqCst),
            1,
            "nested rayon inside a parallel worker must stay on 1 thread"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn stream_honors_lowered_worker_limit_and_cancel() {
        use std::sync::atomic::AtomicBool;

        let limit = Arc::new(AtomicUsize::new(4));
        let completed = Arc::new(AtomicUsize::new(0));
        let mut admissions = Vec::new();
        run_ordered_stream(
            1usize..=6,
            || limit.load(Ordering::Relaxed),
            1000,
            None,
            |page| -> Result<BatchStep<usize, ()>, String> {
                admissions.push((page, completed.load(Ordering::SeqCst)));
                if page == 3 {
                    limit.store(1, Ordering::Relaxed);
                }
                Ok(BatchStep::Work {
                    input: page,
                    weight: 100,
                })
            },
            |page, _| -> Result<usize, String> {
                std::thread::sleep(Duration::from_millis(5));
                Ok(page)
            },
            |_| 10,
            |out| {
                let BatchOutput::Worked(page) = out else {
                    unreachable!()
                };
                assert_eq!(page, completed.fetch_add(1, Ordering::SeqCst) + 1);
                Ok(())
            },
        )
        .unwrap();
        // Once limit dropped to 1 at page 3, pages 4..=6 had to wait until all prior
        // pages drained and finished in order.
        assert_eq!(&admissions[3..], &[(4, 3), (5, 4), (6, 5)]);

        let cancel = AtomicBool::new(false);
        let prepared = AtomicUsize::new(0);
        let err = run_ordered_stream(
            0usize..10,
            || 2,
            1000,
            Some(&cancel),
            |idx| -> Result<BatchStep<usize, ()>, String> {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                prepared.fetch_add(1, Ordering::SeqCst);
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 100,
                })
            },
            |idx, _| -> Result<usize, String> {
                if idx == 1 {
                    cancel.store(true, Ordering::Relaxed);
                    return Err("cancelled".into());
                }
                Ok(idx)
            },
            |_| 10,
            |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(prepared.load(Ordering::SeqCst) <= 4);
    }

    #[cfg(not(target_family = "wasm"))]
    struct OnWorkerErrorRecordedGuard;

    #[cfg(not(target_family = "wasm"))]
    impl OnWorkerErrorRecordedGuard {
        fn install(cb: impl FnMut() + 'static) -> Self {
            ON_WORKER_ERROR_RECORDED.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(cb));
            });
            Self
        }
    }

    #[cfg(not(target_family = "wasm"))]
    impl Drop for OnWorkerErrorRecordedGuard {
        fn drop(&mut self) {
            ON_WORKER_ERROR_RECORDED.with(|hook| {
                *hook.borrow_mut() = None;
            });
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn stream_stops_preparing_and_surfaces_earlier_worker_error_in_order() {
        #[derive(Default)]
        struct Gate {
            started: usize,
            err2_recorded: bool,
            release_0: bool,
        }
        let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let mut finished = Vec::new();
        let prepared = Arc::new(AtomicUsize::new(0));
        let hook_gate = Arc::clone(&gate);
        let _err_recorded_guard = OnWorkerErrorRecordedGuard::install(move || {
            let (lock, cv) = &*hook_gate;
            lock.lock().unwrap().err2_recorded = true;
            cv.notify_all();
        });

        let result = run_ordered_stream(
            0usize..4,
            || 3,
            1000,
            None,
            |idx| -> Result<BatchStep<usize, ()>, String> {
                prepared.fetch_add(1, Ordering::SeqCst);
                if idx == 3 {
                    let (lock, cv) = &*gate;
                    lock.lock().unwrap().release_0 = true;
                    cv.notify_all();
                    return Err("prepare-3-err".into());
                }
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 100,
                })
            },
            |idx, _| -> Result<usize, String> {
                let (lock, cv) = &*gate;
                {
                    let mut g = lock.lock().unwrap();
                    g.started += 1;
                    cv.notify_all();
                }
                match idx {
                    0 => {
                        let (g, _) = cv
                            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |g| {
                                !g.release_0
                            })
                            .unwrap();
                        assert!(g.release_0, "item 0 timed out waiting for release");
                        Ok(0)
                    }
                    1 => {
                        let (g, _) = cv
                            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |g| {
                                !g.err2_recorded
                            })
                            .unwrap();
                        assert!(g.err2_recorded, "item 1 timed out waiting for item 2 error");
                        Ok(1)
                    }
                    2 => {
                        let (g, _) = cv
                            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |g| {
                                g.started < 3
                            })
                            .unwrap();
                        assert!(g.started >= 3);
                        drop(g);
                        Err("worker-2-err".into())
                    }
                    _ => Ok(idx),
                }
            },
            |out| {
                if *out == 1 {
                    let (lock, cv) = &*gate;
                    lock.lock().unwrap().release_0 = true;
                    cv.notify_all();
                }
                10
            },
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                finished.push(idx);
                Ok(())
            },
        );

        assert_eq!(result.unwrap_err(), "worker-2-err");
        assert_eq!(finished, vec![0, 1]);
        assert_eq!(
            prepared.load(Ordering::SeqCst),
            3,
            "later items must not be prepared once a worker has errored"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn stream_worker_panic_propagates_without_hanging() {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_ordered_stream(
                0usize..4,
                || 2,
                1000,
                None,
                |idx| -> Result<BatchStep<usize, ()>, String> {
                    Ok(BatchStep::Work {
                        input: idx,
                        weight: 100,
                    })
                },
                |idx, _| -> Result<usize, String> {
                    if idx == 0 {
                        panic!("worker-boom");
                    }
                    Ok(idx)
                },
                |_| 10,
                |_| Ok(()),
            )
        }));
        assert!(
            outcome.is_err(),
            "worker panic must propagate cleanly without hanging the stream"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn light_items_overlap_and_preserve_order_with_ready_items() {
        let gate = Arc::new((Mutex::new((0usize, 0usize)), Condvar::new()));
        let mut finished = Vec::new();
        let items: Vec<(usize, bool)> =
            vec![(0, false), (1, true), (2, false), (3, false), (4, false)];

        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap()
            .install(|| {
                run_ordered_batch(
                    items,
                    4,
                    100,
                    |(idx, ready)| -> Result<_, String> {
                        if ready {
                            Ok(BatchStep::Ready(format!("ready-{idx}")))
                        } else {
                            Ok(BatchStep::Work {
                                input: idx,
                                weight: 25,
                            })
                        }
                    },
                    |idx, in_parallel| -> Result<_, String> {
                        assert!(in_parallel, "light batch should run in parallel");
                        let (lock, cv) = &*gate;
                        let mut state = lock.lock().unwrap();
                        state.0 += 1;
                        state.1 = state.1.max(state.0);
                        cv.notify_all();
                        if state.1 < 2 {
                            let _ = cv
                                .wait_timeout_while(state, Duration::from_secs(2), |s| s.1 < 2)
                                .unwrap();
                        } else {
                            drop(state);
                        }
                        lock.lock().unwrap().0 -= 1;
                        Ok(format!("work-{idx}"))
                    },
                    |out| {
                        match out {
                            BatchOutput::Worked(s) | BatchOutput::Ready(s) => finished.push(s),
                        }
                        Ok(())
                    },
                )
            })
            .unwrap();

        let peak = gate.0.lock().unwrap().1;
        assert!(peak >= 2, "expected light items to overlap, peak={peak}");
        assert_eq!(
            finished,
            vec!["work-0", "ready-1", "work-2", "work-3", "work-4"]
        );
    }

    #[test]
    fn heavy_items_never_overlap_and_run_alone_in_order() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut finished = Vec::new();
        // Budget 100: items with weights 120 (over budget), 60, 60 (pair > budget), 150 (over budget).
        let items = vec![(0usize, 120u64), (1, 60), (2, 60), (3, 150)];

        run_ordered_batch(
            items,
            4,
            100,
            |(idx, weight)| -> Result<BatchStep<usize, ()>, String> {
                Ok(BatchStep::Work { input: idx, weight })
            },
            |idx, in_parallel| -> Result<usize, String> {
                assert!(
                    !in_parallel,
                    "heavy item {idx} must run alone, not in parallel"
                );
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                trace.lock().unwrap().push(("work", idx));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(idx)
            },
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                trace.lock().unwrap().push(("finish", idx));
                finished.push(idx);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(peak.load(Ordering::SeqCst), 1);
        assert_eq!(finished, vec![0, 1, 2, 3]);
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                ("work", 0),
                ("finish", 0),
                ("work", 1),
                ("finish", 1),
                ("work", 2),
                ("finish", 2),
                ("work", 3),
                ("finish", 3),
            ]
        );
    }

    #[test]
    fn limit_of_one_runs_sequentially_without_buffering() {
        let mut trace = Vec::new();
        let trace_cell = std::cell::RefCell::new(&mut trace);
        run_ordered_batch(
            0usize..3,
            1,
            1000,
            |idx| -> Result<BatchStep<usize, ()>, String> {
                trace_cell.borrow_mut().push(format!("prep-{idx}"));
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 10,
                })
            },
            |idx, in_parallel| -> Result<usize, String> {
                assert!(!in_parallel);
                Ok(idx)
            },
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                trace_cell.borrow_mut().push(format!("fin-{idx}"));
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(
            trace,
            vec!["prep-0", "fin-0", "prep-1", "fin-1", "prep-2", "fin-2"]
        );
    }

    #[test]
    fn error_in_work_stops_remaining_batches() {
        let prepared = AtomicUsize::new(0);
        let mut finished = Vec::new();
        // The error may stop unstarted work. Make item zero enter its work
        // before item one returns the error, independent of Rayon scheduling.
        let entered_zero = (Mutex::new(false), Condvar::new());
        let run = || {
            run_ordered_batch(
                0usize..8,
                2,
                100,
                |idx| -> Result<BatchStep<usize, ()>, String> {
                    prepared.fetch_add(1, Ordering::SeqCst);
                    Ok(BatchStep::Work {
                        input: idx,
                        weight: 25,
                    })
                },
                |idx, _| -> Result<usize, String> {
                    if idx == 1 {
                        let (entered, ready) = &entered_zero;
                        let (entered, _) = ready
                            .wait_timeout_while(
                                entered.lock().unwrap(),
                                Duration::from_secs(60),
                                |entered| !*entered,
                            )
                            .unwrap();
                        assert!(*entered, "item zero must enter before item one fails");
                        Err("boom".into())
                    } else {
                        let (entered, ready) = &entered_zero;
                        *entered.lock().unwrap() = true;
                        ready.notify_one();
                        Ok(idx)
                    }
                },
                |out| {
                    let BatchOutput::Worked(idx) = out else {
                        unreachable!()
                    };
                    finished.push(idx);
                    Ok(())
                },
            )
        };
        #[cfg(not(target_family = "wasm"))]
        let result = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap()
            .install(run);
        #[cfg(target_family = "wasm")]
        let result = {
            let mut run = run;
            run()
        };
        let err = result.unwrap_err();

        assert_eq!(err, "boom");
        // Only the first batch [0, 1] was prepared; items 2..8 never ran.
        assert_eq!(prepared.load(Ordering::SeqCst), 2);
        assert_eq!(finished, vec![0]);
    }

    #[test]
    fn cancel_in_finish_stops_remaining_items_and_batches() {
        let prepared = AtomicUsize::new(0);
        let mut finished = Vec::new();

        let err = run_ordered_batch(
            0usize..8,
            4,
            100,
            |idx| -> Result<BatchStep<usize, ()>, String> {
                prepared.fetch_add(1, Ordering::SeqCst);
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 20,
                })
            },
            |idx, _| -> Result<usize, String> { Ok(idx) },
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                if idx == 1 {
                    return Err("cancelled".into());
                }
                finished.push(idx);
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(err, "cancelled");
        assert_eq!(finished, vec![0]);
        // At most the first batch (4 items) was prepared; items 4..8 were never prepared.
        assert!(prepared.load(Ordering::SeqCst) <= 4);
    }

    #[test]
    fn live_worker_count_throttles_during_dip_and_recovers_to_ceiling() {
        assert_eq!(live_worker_count(8, Some(0)), 1);
        assert_eq!(live_worker_count(8, Some(512)), 1);
        assert_eq!(live_worker_count(8, Some(1024)), 2);
        assert_eq!(live_worker_count(8, Some(4096)), 8);
        assert_eq!(live_worker_count(2, Some(4096)), 2);
        assert_eq!(live_worker_count(4, None), 4);
    }

    #[test]
    fn zero_bytes_free_gives_minimum_workers_while_failed_query_keeps_last_known() {
        assert_eq!(live_worker_count_or_keep(8, Some(0), 6), 1);
        assert_eq!(live_worker_count_or_keep(8, None, 1), 1);
        assert_eq!(live_worker_count_or_keep(8, None, 6), 6);
        assert_eq!(live_worker_count_or_keep(3, None, 6), 3);

        // Platform parsers preserve a valid 0-bytes-free reading as Some(0)
        // and reserve None for failed/unreadable OS queries.
        assert_eq!(
            parse_linux_meminfo_available_bytes("MemAvailable:       0 kB\n", None, None),
            Some(0)
        );
        assert_eq!(
            parse_linux_meminfo_available_bytes(
                "MemAvailable: 1048576 kB\n",
                Some("1048576\n"),
                Some("1048576\n")
            ),
            Some(0)
        );
        assert_eq!(parse_linux_meminfo_available_bytes("", None, None), None);

        assert_eq!(
            macos_available_memory_bytes(Some(16_384), Some(0), Some(0), Some(0)),
            Some(0)
        );
        assert_eq!(
            macos_available_memory_bytes(Some(16_384), None, Some(0), Some(0)),
            None
        );

        assert_eq!(windows_available_memory_bytes(true, 0), Some(0));
        assert_eq!(windows_available_memory_bytes(false, 0), None);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn ordered_stream_recovers_parallelism_after_transient_one_worker_dip() {
        use std::sync::{Arc, Barrier};

        let available_mb = AtomicUsize::new(512);
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let pair_barrier = Arc::new(Barrier::new(2));
        let mut finished = Vec::new();

        run_ordered_stream(
            0usize..5,
            || live_worker_count(4, Some(available_mb.load(Ordering::SeqCst))),
            10_000,
            None,
            |idx| -> Result<BatchStep<usize, ()>, String> {
                Ok(BatchStep::Work {
                    input: idx,
                    weight: 100,
                })
            },
            |idx, in_parallel| -> Result<usize, String> {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                if idx == 0 {
                    assert!(
                        !in_parallel,
                        "first page during memory dip must run solo (1 worker)"
                    );
                    // Simulate free RAM recovering right after page 0 finishes.
                    available_mb.store(4096, Ordering::SeqCst);
                } else if idx == 1 || idx == 2 {
                    // Both pages must execute concurrently once memory recovers;
                    // a barrier would deadlock if the job stayed stuck at 1 worker.
                    pair_barrier.wait();
                }
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(idx)
            },
            |_| 100,
            |out| {
                let BatchOutput::Worked(idx) = out else {
                    unreachable!()
                };
                finished.push(idx);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(finished, vec![0, 1, 2, 3, 4]);
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "expected stream to recover parallel workers after transient dip, peak={}",
            peak.load(Ordering::SeqCst)
        );
    }
}
