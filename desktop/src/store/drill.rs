//! Named crash points of the save transaction (section 10.2). Outside tests they do nothing.
//!
//! In tests a point can run a hook on the calling thread (an external writer racing the save, an injected
//! failure), or, in a child process the interruption drills start, stop the process there: the child
//! writes a marker and waits, and the parent kills it for real before it recovers the copy.

use std::io;

/// An error a test hook injects to stand for a failure only some systems produce, such as the sharing
/// violation that sends a Windows replacement to its journaled fallback.
#[derive(Debug)]
pub struct Forced;

impl std::fmt::Display for Forced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a failure a drill forced")
    }
}

impl std::error::Error for Forced {}

pub fn is_forced(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Forced>())
}

#[cfg(not(test))]
pub fn point(_name: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
pub use testing::point;

#[cfg(test)]
pub mod testing {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io;
    use std::time::Duration;

    /// The point a drill child stops at, its occurrence (1 is the first) and the marker it writes there.
    pub const PAUSE_ENV: &str = "EVB_STORE_DRILL_PAUSE";
    pub const MARKER_ENV: &str = "EVB_STORE_DRILL_MARKER";

    type Hook = Box<dyn FnMut() -> io::Result<()>>;

    thread_local! {
        static HOOKS: RefCell<HashMap<String, Hook>> = RefCell::new(HashMap::new());
        static SEEN: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
    }

    /// Runs `hook` each time this thread reaches `name`, until `clear`.
    pub fn on(name: &str, hook: impl FnMut() -> io::Result<()> + 'static) {
        HOOKS.with(|hooks| hooks.borrow_mut().insert(name.into(), Box::new(hook)));
    }

    pub fn clear() {
        HOOKS.with(|hooks| hooks.borrow_mut().clear());
        SEEN.with(|seen| seen.borrow_mut().clear());
    }

    pub fn point(name: &str) -> io::Result<()> {
        let seen = SEEN.with(|seen| {
            let mut seen = seen.borrow_mut();
            let count = seen.entry(name.into()).or_insert(0);
            *count += 1;
            *count
        });
        if let Ok(pause) = std::env::var(PAUSE_ENV) {
            let (wanted, occurrence) = pause
                .split_once('#')
                .map_or((pause.as_str(), 1), |(wanted, n)| {
                    (wanted, n.parse().unwrap_or(1))
                });
            if wanted == name && occurrence == seen {
                let marker = std::env::var(MARKER_ENV).expect("a drill child has a marker");
                std::fs::write(marker, name).expect("the drill marker is writable");
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
        }
        let hook = HOOKS.with(|hooks| hooks.borrow_mut().remove(name));
        let Some(mut hook) = hook else {
            return Ok(());
        };
        let result = hook();
        HOOKS.with(|hooks| {
            hooks.borrow_mut().entry(name.into()).or_insert(hook);
        });
        result
    }
}
