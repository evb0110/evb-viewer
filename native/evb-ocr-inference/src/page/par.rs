//! Intra-page parallelism using `std::thread::scope` on native targets when the caller
//! requests `threads > 1` (e.g. single-page or tail jobs with spare cores).
//! Single-thread and WASM stay zero-overhead sequential.
use std::cell::Cell;

thread_local! {
    static THREADS: Cell<usize> = const { Cell::new(1) };
}

pub fn threads() -> usize {
    #[cfg(target_family = "wasm")]
    {
        1
    }
    #[cfg(not(target_family = "wasm"))]
    {
        THREADS.with(Cell::get)
    }
}

pub fn with_threads<R>(n: usize, f: impl FnOnce() -> R) -> R {
    #[cfg(target_family = "wasm")]
    {
        let _ = n;
        f()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let prev = THREADS.with(|c| c.replace(n.max(1)));
        struct Reset(usize);
        impl Drop for Reset {
            fn drop(&mut self) {
                THREADS.with(|c| c.set(self.0));
            }
        }
        let _guard = Reset(prev);
        f()
    }
}

pub fn run(n: usize, f: impl Fn(usize) + Sync) {
    #[cfg(not(target_family = "wasm"))]
    if n > 1 {
        std::thread::scope(|s| {
            let f = &f;
            for k in 1..n {
                s.spawn(move || f(k));
            }
            f(0);
        });
        return;
    }
    for i in 0..n {
        f(i);
    }
}

pub fn join<A: Send, B: Send>(
    a: impl FnOnce() -> A + Send,
    b: impl FnOnce() -> B + Send,
) -> (A, B) {
    #[cfg(not(target_family = "wasm"))]
    if threads() > 1 {
        return std::thread::scope(|s| {
            let hb = s.spawn(b);
            // The other branch already occupies one thread. Row operations
            // inside this branch may divide only the remaining allowance.
            let ra = with_threads(threads() - 1, a);
            let rb = hb.join().expect("par::join worker panicked");
            (ra, rb)
        });
    }
    (a(), b())
}

pub fn map<T: Sync, R: Send>(items: &[T], min: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    #[cfg(not(target_family = "wasm"))]
    {
        let t = threads();
        if t > 1 && items.len() >= min.max(2) {
            let workers = t.min(items.len());
            let chunk = items.len().div_ceil(workers);
            let mut parts: Vec<Vec<R>> = std::thread::scope(|s| {
                let f = &f;
                let chunks: Vec<&[T]> = items.chunks(chunk).collect();
                let mut handles = Vec::with_capacity(chunks.len().saturating_sub(1));
                for &c in &chunks[1..] {
                    handles.push(s.spawn(move || c.iter().map(f).collect::<Vec<R>>()));
                }
                let first: Vec<R> = chunks[0].iter().map(f).collect();
                let mut out = Vec::with_capacity(chunks.len());
                out.push(first);
                for h in handles {
                    out.push(h.join().expect("par::map worker panicked"));
                }
                out
            });
            let mut result = Vec::with_capacity(items.len());
            for p in parts.drain(..) {
                result.extend(p);
            }
            return result;
        }
    }
    let _ = min;
    items.iter().map(f).collect()
}

pub fn rows_mut<T: Send>(
    out: &mut [T],
    row: usize,
    min: usize,
    f: impl Fn(usize, &mut [T]) + Sync,
) {
    #[cfg(not(target_family = "wasm"))]
    {
        let t = threads();
        let nrows = if row > 0 { out.len() / row } else { 0 };
        if t > 1 && nrows >= min.max(2) {
            let workers = t.min(nrows);
            let chunk_rows = nrows.div_ceil(workers);
            let chunk_elems = chunk_rows * row;
            std::thread::scope(|s| {
                let f = &f;
                let mut rest = out;
                let mut y0 = 0usize;
                let mut first_slice: Option<&mut [T]> = None;
                while !rest.is_empty() {
                    let take = chunk_elems.min(rest.len());
                    let (head, tail) = rest.split_at_mut(take);
                    let cur_y = y0;
                    y0 += take / row;
                    if first_slice.is_none() {
                        first_slice = Some(head);
                    } else {
                        s.spawn(move || f(cur_y, head));
                    }
                    rest = tail;
                }
                if let Some(first) = first_slice {
                    f(0, first);
                }
            });
            return;
        }
    }
    let _ = (row, min);
    f(0, out)
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn joining_two_masks_leaves_room_for_the_second_mask_during_row_work() {
    for budget in [1, 2, 4] {
        let (mut ids, other) = with_threads(budget, || {
            join(
                || map(&[0; 12], 2, |_| std::thread::current().id()),
                || std::thread::current().id(),
            )
        });
        ids.push(other);
        assert_eq!(
            ids.into_iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            budget
        );
    }
}
