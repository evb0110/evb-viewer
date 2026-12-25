//! Threads for work that must survive a refusal. The system can refuse a new thread (process limit,
//! no memory), and `thread::spawn` ends the app then. Here the work is never lost: it always runs
//! once, on its own thread or on the caller's.
use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    thread,
};

/// A named thread, for a caller that handles the refusal itself.
pub(crate) fn builder(name: &str) -> thread::Builder {
    let builder = thread::Builder::new().name(name.to_owned());
    #[cfg(test)]
    if refusal::active() {
        // No address space holds this stack, so the system itself refuses the thread.
        return builder.stack_size(usize::MAX / 8);
    }
    builder
}

/// Calls `work` once: on a new thread with `None`, or on this one with the system's refusal. Short
/// work ignores the refusal and just runs. Long work reports it as its own failure and returns.
pub(crate) fn run(name: &str, work: impl FnOnce(Option<io::Error>) + Send + 'static) {
    let work = Arc::new(Mutex::new(Some(work)));
    let theirs = work.clone();
    let take = |work: &Mutex<Option<_>>| work.lock().unwrap_or_else(PoisonError::into_inner).take();
    let spawned = builder(name).spawn(move || {
        if let Some(work) = take(&theirs) {
            work(None);
        }
    });
    if let Err(error) = spawned {
        crate::app_log::error(&format!("cannot start the thread {name}: {error}"));
        if let Some(work) = take(&work) {
            work(Some(error));
        }
    }
}

/// Runs `work` on all `items` at the same time and returns the results in order. An item that gets
/// no thread runs on this one.
pub(crate) fn each<T: Sync, R: Send>(
    name: &str,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<thread::Result<R>> {
    let work = &work;
    thread::scope(|scope| {
        let threads: Vec<_> = items
            .iter()
            .map(|item| builder(name).spawn_scoped(scope, move || work(item)))
            .collect();
        threads
            .into_iter()
            .zip(items)
            .map(|(thread, item)| match thread {
                Ok(thread) => thread.join(),
                Err(_) => Ok(work(item)),
            })
            .collect()
    })
}

/// Makes the system refuse every thread that `builder` asks for on this thread.
#[cfg(test)]
pub(crate) mod refusal {
    use std::cell::Cell;

    thread_local!(static ACTIVE: Cell<bool> = const { Cell::new(false) });

    pub(super) fn active() -> bool {
        ACTIVE.get()
    }

    pub(crate) fn during<T>(run: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                ACTIVE.set(false);
            }
        }
        ACTIVE.set(true);
        let _reset = Reset;
        run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn worker_runs_refused_work_once_on_the_caller() {
        let caller = thread::current().id();
        let (tx, rx) = mpsc::channel();
        let report = |tx: mpsc::Sender<_>| {
            run("worker-test", move |refused| {
                tx.send((refused.is_some(), thread::current().id()))
                    .unwrap();
            })
        };
        report(tx.clone());
        let (refused, thread) = rx.recv().unwrap();
        assert!(!refused && thread != caller);
        refusal::during(|| report(tx));
        assert_eq!(rx.iter().collect::<Vec<_>>(), [(true, caller)]);
    }

    #[test]
    fn worker_each_keeps_the_order_with_and_without_threads() {
        let square = || {
            each("worker-test", &[1, 2, 3], |n| {
                (n * n, thread::current().id())
            })
            .into_iter()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
        };
        let caller = thread::current().id();
        let own = square();
        assert!(own.iter().all(|(_, thread)| *thread != caller));
        let refused = refusal::during(square);
        assert!(refused.iter().all(|(_, thread)| *thread == caller));
        for results in [own, refused] {
            assert_eq!(results.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 4, 9]);
        }
    }
}
