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

/// Maximum concurrent items in one ordered batch.
pub const MAX_BATCH_WORKERS: usize = 8;

/// Aggregate decoded working-set budget (bytes, `pixels * channels`) allowed
/// concurrently inside one ordered parallel batch for a host's `memory_mb`.
///
/// Reserves 256 MiB for process/source/writer overhead and budgets 1/4 of the
/// remainder for raw decoded rasters (so decoded + encoder/filter working sets
/// stay well within `memory_mb`). Heavy items whose own weight exceeds this
/// budget still run safely, alone.
pub fn decoded_batch_budget(memory_mb: Option<usize>) -> u64 {
    let memory_mb = memory_mb.unwrap_or(DEFAULT_MEMORY_MB) as u64;
    let usable_mb = memory_mb.saturating_sub(256) / 4;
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
}
