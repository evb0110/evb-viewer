//! One owner for UI content read in the background.
//!
//! Replaces per-panel `Loading | Ready | Empty | Unavailable` state machines,
//! duplicate key checks, ad-hoc task fields and separate [`DelayedLoading`]
//! timers. Starting a new read keeps the previously shown answer painted until
//! the replacement for the wanted key lands, while commands act only on
//! [`Kept::current`] so they can never mutate the previous page's content.

use super::motion::DelayedLoading;
use gpui::{Context, Task, Window};
use std::future::Future;
use std::time::Duration;

/// Outcome of the UI-thread preparation step in [`Kept::load_staged`].
pub enum Stage<P, T> {
    /// Spawn the background read closure with `P`.
    Read(P),
    /// Skip the background read and land `T` immediately.
    Ready(T),
    /// Skip the background read and clear `wanted`, keeping `shown` untouched.
    Cancel,
}

/// Owns background-loaded content of type `T` keyed by `K`.
///
/// - Paint reads [`Self::shown`]: old content stays painted while a replacement
///   read is in flight, so starting a read can never blank a surface.
/// - Commands act on [`Self::current`]: returns `None` while another key is
///   wanted, so clicks and shortcuts can never mutate stale content.
/// - Loading feedback uses [`Self::waiting_shown`], applying the single 300 ms
///   reveal gate from [`super::motion::LOADING_REVEAL_DELAY`].
pub struct Kept<K, T> {
    shown: Option<(K, T)>,
    wanted: Option<K>,
    loading: DelayedLoading,
    task: Option<Task<()>>,
    cancel: Option<Box<dyn FnOnce()>>,
}

impl<K, T> Drop for Kept<K, T> {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl<K, T> Default for Kept<K, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, T> Kept<K, T> {
    pub fn new() -> Self {
        Self {
            shown: None,
            wanted: None,
            loading: DelayedLoading::default(),
            task: None,
            cancel: None,
        }
    }

    /// What to **paint**: the last arrived answer, even while a replacement
    /// read is in flight.
    pub fn shown(&self) -> Option<&T> {
        self.shown.as_ref().map(|(_, value)| value)
    }

    /// The `(key, value)` currently painted.
    pub fn shown_entry(&self) -> Option<(&K, &T)> {
        self.shown.as_ref().map(|(key, value)| (key, value))
    }

    /// The key of the painted answer, if any.
    pub fn shown_key(&self) -> Option<&K> {
        self.shown.as_ref().map(|(key, _)| key)
    }

    /// What commands may **act on**: `None` while a read for another key is
    /// still in flight.
    pub fn current(&self) -> Option<&T> {
        if self.wanted.is_some() {
            return None;
        }
        self.shown()
    }

    /// The `(key, value)` commands may act on (`None` while waiting).
    pub fn current_entry(&self) -> Option<(&K, &T)> {
        if self.wanted.is_some() {
            return None;
        }
        self.shown_entry()
    }

    /// The key currently being loaded, if any.
    pub fn wanted_key(&self) -> Option<&K> {
        self.wanted.as_ref()
    }

    /// Whether a background read is currently in flight.
    pub fn is_waiting(&self) -> bool {
        self.wanted.is_some()
    }

    /// The one 300 ms loading-indicator rule: `true` only while waiting AND
    /// the read has been in flight for at least 300 ms.
    pub fn waiting_shown(&self) -> bool {
        self.wanted.is_some() && self.loading.is_shown()
    }

    /// Controls keep their enabled look during the first 300 ms of a read (while
    /// clicks are ignored because [`Self::current`] is `None`) and dim only once
    /// [`Self::waiting_shown`] is true.
    pub fn controls_dimmed(&self) -> bool {
        self.waiting_shown()
    }

    /// Drops any in-flight read without blanking [`Self::shown`]. Use when a
    /// view must temporarily pause starting new reads (e.g. awaiting a page map)
    /// while keeping previously shown content visible.
    pub fn cancel_pending(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.wanted = None;
        self.task = None;
        self.loading.clear();
    }

    /// Replaces the shown answer synchronously for `key` (for local edits such
    /// as Undo/Redo/Reset that already know the answer for the current key) and
    /// cancels any older in-flight read.
    pub fn set_ready(&mut self, key: K, value: T) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.shown = Some((key, value));
        self.wanted = None;
        self.task = None;
        self.loading.clear();
    }

    /// Clears all state: **only** for another document, a closed document, or a
    /// protected document — never for a new page, revision, or setting.
    pub fn forget(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.shown = None;
        self.wanted = None;
        self.task = None;
        self.loading.clear();
    }

    /// Starts a blocking background read for `key` if `key` is not already
    /// shown or wanted. Returns `true` when a new background read was started.
    ///
    /// - If `wanted == Some(key)`: no-op (`false`).
    /// - If `shown` already holds `key`: cancels any stale pending read so
    ///   [`Self::current`] immediately points to `shown` again (`false`).
    /// - Otherwise: drops the older task, keeps `shown`, arms the 300 ms
    ///   loading delay, runs `read` on the background executor, and maps the
    ///   result into `T` on the UI thread only if `wanted` still matches `key`.
    pub fn load<E, R, Slot, Map>(
        &mut self,
        key: K,
        cx: &mut Context<E>,
        slot: Slot,
        read: impl FnOnce() -> R + Send + 'static,
        map: Map,
    ) -> bool
    where
        K: PartialEq + Clone + 'static,
        T: 'static,
        E: 'static,
        R: Send + 'static,
        Slot: Fn(&mut E) -> Option<&mut Self> + 'static,
        Map: FnOnce(&mut E, &K, R, &mut Context<E>) -> T + 'static,
    {
        self.load_async(key, cx, slot, move || async move { read() }, map)
    }

    /// Async-future variant of [`Self::load`].
    pub fn load_async<E, R, Fut, Slot, Map>(
        &mut self,
        key: K,
        cx: &mut Context<E>,
        slot: Slot,
        read: impl FnOnce() -> Fut + Send + 'static,
        map: Map,
    ) -> bool
    where
        K: PartialEq + Clone + 'static,
        T: 'static,
        E: 'static,
        R: Send + 'static,
        Fut: Future<Output = R> + Send + 'static,
        Slot: Fn(&mut E) -> Option<&mut Self> + 'static,
        Map: FnOnce(&mut E, &K, R, &mut Context<E>) -> T + 'static,
    {
        if self.wanted.as_ref() == Some(&key) {
            return false;
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(shown_key, _)| shown_key == &key)
        {
            if self.wanted.is_some() {
                self.cancel_pending();
                cx.notify();
            }
            return false;
        }
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.wanted = Some(key.clone());
        self.loading.active(true, cx);
        let bg = cx.background_executor().spawn(read());
        let expected = key;
        self.task = Some(cx.spawn(async move |owner, cx| {
            let raw = bg.await;
            let _ = owner.update(cx, |owner, cx| {
                if slot(owner).is_none_or(|kept| kept.wanted.as_ref() != Some(&expected)) {
                    return;
                }
                let value = map(owner, &expected, raw, cx);
                if let Some(kept) = slot(owner)
                    && kept.wanted.as_ref() == Some(&expected)
                {
                    kept.shown = Some((expected, value));
                    kept.wanted = None;
                    kept.task = None;
                    kept.cancel = None;
                    kept.loading.clear();
                    cx.notify();
                }
            });
        }));
        true
    }

    /// Window-aware variant of [`Self::load`] for callbacks that update
    /// window-bound controls when the read lands.
    pub fn load_in<E, R, Slot, Map>(
        &mut self,
        key: K,
        window: &mut Window,
        cx: &mut Context<E>,
        slot: Slot,
        read: impl FnOnce() -> R + Send + 'static,
        map: Map,
    ) -> bool
    where
        K: PartialEq + Clone + 'static,
        T: 'static,
        E: 'static,
        R: Send + 'static,
        Slot: Fn(&mut E) -> Option<&mut Self> + 'static,
        Map: FnOnce(&mut E, &K, R, &mut Window, &mut Context<E>) -> T + 'static,
    {
        if self.wanted.as_ref() == Some(&key) {
            return false;
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(shown_key, _)| shown_key == &key)
        {
            if self.wanted.is_some() {
                self.cancel_pending();
                cx.notify();
            }
            return false;
        }
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.wanted = Some(key.clone());
        self.loading.active(true, cx);
        let bg = cx.background_executor().spawn(async move { read() });
        let expected = key;
        self.task = Some(cx.spawn_in(window, async move |owner, cx| {
            let raw = bg.await;
            let _ = owner.update_in(cx, |owner, window, cx| {
                if slot(owner).is_none_or(|kept| kept.wanted.as_ref() != Some(&expected)) {
                    return;
                }
                let value = map(owner, &expected, raw, window, cx);
                if let Some(kept) = slot(owner)
                    && kept.wanted.as_ref() == Some(&expected)
                {
                    kept.shown = Some((expected, value));
                    kept.wanted = None;
                    kept.task = None;
                    kept.cancel = None;
                    kept.loading.clear();
                    cx.notify();
                }
            });
        }));
        true
    }

    /// Debounced / cancellable / staged background read.
    ///
    /// After optional `delay`, runs `prepare` on the UI thread:
    /// - [`Stage::Read`] spawns `read(input)` on the background executor and maps
    ///   its output via `map` (`Some(value)` lands into `shown`; `None` clears
    ///   `wanted` while keeping `shown` untouched, e.g. on cooperative cancel).
    /// - [`Stage::Ready`] skips the background read and lands immediately.
    /// - [`Stage::Cancel`] skips the background read and clears `wanted`, keeping
    ///   `shown` untouched.
    ///
    /// `cancel`, if given, runs synchronously whenever this read is replaced,
    /// cancelled, forgotten, or dropped before completion.
    #[allow(clippy::too_many_arguments)]
    pub fn load_staged<E, P, R, Slot, Prepare, Read, Map>(
        &mut self,
        key: K,
        delay: Option<Duration>,
        cancel: Option<Box<dyn FnOnce()>>,
        cx: &mut Context<E>,
        slot: Slot,
        prepare: Prepare,
        read: Read,
        map: Map,
    ) -> bool
    where
        K: PartialEq + Clone + 'static,
        T: 'static,
        E: 'static,
        P: Send + 'static,
        R: Send + 'static,
        Slot: Fn(&mut E) -> Option<&mut Self> + 'static,
        Prepare: FnOnce(&mut E, &K, &mut Context<E>) -> Stage<P, T> + 'static,
        Read: FnOnce(P) -> R + Send + 'static,
        Map: FnOnce(&mut E, &K, R, &mut Context<E>) -> Option<T> + 'static,
    {
        if self.wanted.as_ref() == Some(&key) {
            return false;
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(shown_key, _)| shown_key == &key)
        {
            if self.wanted.is_some() {
                self.cancel_pending();
                cx.notify();
            }
            return false;
        }
        if let Some(prev_cancel) = self.cancel.take() {
            prev_cancel();
        }
        self.wanted = Some(key.clone());
        self.cancel = cancel;
        self.loading.active(true, cx);
        let expected = key;
        self.task = Some(cx.spawn(async move |owner, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            let prepared = owner.update(cx, |owner, cx| {
                if slot(owner).is_none_or(|kept| kept.wanted.as_ref() != Some(&expected)) {
                    return None;
                }
                match prepare(owner, &expected, cx) {
                    Stage::Read(input) => Some(input),
                    Stage::Ready(value) => {
                        if let Some(kept) = slot(owner)
                            && kept.wanted.as_ref() == Some(&expected)
                        {
                            kept.shown = Some((expected.clone(), value));
                            kept.wanted = None;
                            kept.task = None;
                            kept.cancel = None;
                            kept.loading.clear();
                            cx.notify();
                        }
                        None
                    }
                    Stage::Cancel => {
                        if let Some(kept) = slot(owner)
                            && kept.wanted.as_ref() == Some(&expected)
                        {
                            kept.wanted = None;
                            kept.task = None;
                            kept.cancel = None;
                            kept.loading.clear();
                            cx.notify();
                        }
                        None
                    }
                }
            });
            let Ok(Some(input)) = prepared else {
                return;
            };
            let raw = cx
                .background_executor()
                .spawn(async move { read(input) })
                .await;
            let _ = owner.update(cx, |owner, cx| {
                if slot(owner).is_none_or(|kept| kept.wanted.as_ref() != Some(&expected)) {
                    return;
                }
                let landed = map(owner, &expected, raw, cx);
                if let Some(kept) = slot(owner)
                    && kept.wanted.as_ref() == Some(&expected)
                {
                    if let Some(value) = landed {
                        kept.shown = Some((expected, value));
                    }
                    kept.wanted = None;
                    kept.task = None;
                    kept.cancel = None;
                    kept.loading.clear();
                    cx.notify();
                }
            });
        }));
        true
    }

    /// Marks `key` as wanted without spawning a new background task (for
    /// callers whose work is driven by an external subscription or job stream)
    /// and delivers through [`Self::land`]. Keeps `shown` painted and starts
    /// the 300 ms loading delay.
    pub fn begin<E: 'static>(&mut self, key: K, cx: &mut Context<E>) -> bool
    where
        K: PartialEq,
    {
        if self.wanted.as_ref() == Some(&key) {
            return false;
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(shown_key, _)| shown_key == &key)
        {
            if self.wanted.is_some() {
                self.cancel_pending();
                cx.notify();
            }
            return false;
        }
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
        self.wanted = Some(key);
        self.task = None;
        self.loading.active(true, cx);
        true
    }

    /// Lands an externally driven result started by [`Self::begin`]. An answer
    /// whose key does not match `wanted` is ignored and returns `false`.
    #[cfg(test)]
    pub(crate) fn land(&mut self, key: K, value: T) -> bool
    where
        K: PartialEq,
    {
        if self.wanted.as_ref() != Some(&key) {
            return false;
        }
        self.shown = Some((key, value));
        self.wanted = None;
        self.task = None;
        self.cancel = None;
        self.loading.clear();
        true
    }

    #[cfg(test)]
    pub(crate) fn force_waiting_elapsed_for_test(&mut self, elapsed: Duration) {
        self.loading.force_elapsed_for_test(elapsed);
    }
}

/// Shared every-frame stability checker for GPUI visual tests.
///
/// Draws the initial frame, executes `action`, draws immediately before any
/// background step completes, then draws after **every** single executor step
/// until settled. Fails if any selector present in the first and last frames
/// vanished on any intermediate frame.
#[cfg(test)]
pub(crate) fn assert_stable_across_frames(
    cx: &mut gpui::VisualTestContext,
    selectors: &[&'static str],
    action: impl FnOnce(&mut gpui::VisualTestContext),
) -> Vec<Vec<bool>> {
    assert_stable_across_frames_with_clock(cx, selectors, None, action)
}

/// Like [`assert_stable_across_frames`], additionally advancing the test clock
/// in small increments up to `clock_advance` so debounced background reads
/// (e.g. settle timers) are stepped frame-by-frame too.
#[cfg(test)]
pub(crate) fn assert_stable_across_frames_with_clock(
    cx: &mut gpui::VisualTestContext,
    selectors: &[&'static str],
    clock_advance: Option<Duration>,
    action: impl FnOnce(&mut gpui::VisualTestContext),
) -> Vec<Vec<bool>> {
    let snapshot = |cx: &mut gpui::VisualTestContext| -> Vec<bool> {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        selectors
            .iter()
            .map(|sel| cx.debug_bounds(sel).is_some())
            .collect()
    };

    let mut frames = vec![snapshot(cx)];
    action(cx);
    // Frame immediately after the action, before any background task steps.
    frames.push(snapshot(cx));

    let drain_steps = |cx: &mut gpui::VisualTestContext, frames: &mut Vec<Vec<bool>>| {
        for _ in 0..256 {
            if !cx.background_executor.tick() {
                break;
            }
            frames.push(snapshot(cx));
        }
    };

    drain_steps(cx, &mut frames);
    if let Some(total) = clock_advance {
        let step = Duration::from_millis(20);
        let mut elapsed = Duration::ZERO;
        while elapsed < total {
            let dt = step.min(total - elapsed);
            cx.background_executor.advance_clock(dt);
            elapsed += dt;
            frames.push(snapshot(cx));
            drain_steps(cx, &mut frames);
        }
    }
    cx.run_until_parked();
    frames.push(snapshot(cx));

    let first = &frames[0];
    let last = frames.last().unwrap();
    for (idx, selector) in selectors.iter().enumerate() {
        if first[idx] && last[idx] {
            for (frame_ix, frame) in frames.iter().enumerate().skip(1).take(frames.len() - 2) {
                assert!(
                    frame[idx],
                    "selector `{selector}` vanished on frame {frame_ix} of {} (present in first and last frame; timeline={:?})",
                    frames.len(),
                    frames.iter().map(|f| f[idx]).collect::<Vec<_>>()
                );
            }
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::motion::LOADING_REVEAL_DELAY;
    use gpui::{IntoElement, Render, TestAppContext, Window, div, prelude::*};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Host {
        kept: Kept<usize, String>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let text = self
                .kept
                .shown()
                .cloned()
                .unwrap_or_else(|| "none".to_string());
            div()
                .id("kept-host")
                .when(self.kept.shown().is_some(), |el| {
                    el.debug_selector(|| "kept-content".into())
                })
                .child(text)
        }
    }

    #[gpui::test]
    fn kept_keeps_shown_while_loading_drops_stale_answers_and_gates_delay(cx: &mut TestAppContext) {
        let reads = Arc::new(AtomicUsize::new(0));
        let (host, cx) = cx.add_window_view(|_, _| Host { kept: Kept::new() });

        // 1. Load key 1: waiting before landing, not dimmed before 300ms.
        let r1 = Arc::clone(&reads);
        host.update(cx, |host, cx| {
            assert!(host.kept.load(
                1,
                cx,
                |h| Some(&mut h.kept),
                move || {
                    r1.fetch_add(1, Ordering::SeqCst);
                    "page-1".to_string()
                },
                |_, _, text, _| text,
            ));
            assert!(host.kept.is_waiting());
            assert!(!host.kept.waiting_shown());
            assert!(host.kept.shown().is_none());
            assert!(host.kept.current().is_none());

            // Same wanted key is a no-op.
            assert!(!host.kept.load(
                1,
                cx,
                |h| Some(&mut h.kept),
                || "duplicate".to_string(),
                |_, _, text, _| text,
            ));
        });
        cx.run_until_parked();
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        host.read_with(cx, |host, _| {
            assert_eq!(host.kept.shown().map(String::as_str), Some("page-1"));
            assert_eq!(host.kept.current().map(String::as_str), Some("page-1"));
            assert!(!host.kept.is_waiting());
        });

        // Same shown key is a no-op.
        host.update(cx, |host, cx| {
            assert!(!host.kept.load(
                1,
                cx,
                |h| Some(&mut h.kept),
                || "redundant".to_string(),
                |_, _, text, _| text,
            ));
        });

        // 2. Start loading key 2, then immediately supersede with key 3:
        //    key 1 stays painted (`shown`), commands see `current() == None`,
        //    and key 2 can never land.
        let frames = assert_stable_across_frames(cx, &["kept-content"], |cx| {
            host.update(cx, |host, cx| {
                assert!(host.kept.load(
                    2,
                    cx,
                    |h| Some(&mut h.kept),
                    || "page-2".to_string(),
                    |_, _, text, _| text,
                ));
                assert_eq!(host.kept.shown().map(String::as_str), Some("page-1"));
                assert!(host.kept.current().is_none());
                assert!(!host.kept.waiting_shown());

                assert!(host.kept.load(
                    3,
                    cx,
                    |h| Some(&mut h.kept),
                    || "page-3".to_string(),
                    |_, _, text, _| text,
                ));
                // Out-of-order key 2 cannot land.
                assert!(!host.kept.land(2, "stale-2".to_string()));
                assert_eq!(host.kept.shown().map(String::as_str), Some("page-1"));
            });
        });
        assert!(frames.len() >= 3);
        host.read_with(cx, |host, _| {
            assert_eq!(host.kept.shown().map(String::as_str), Some("page-3"));
            assert_eq!(host.kept.current().map(String::as_str), Some("page-3"));
        });

        // 3. Returning to the already-shown key while another key is wanted
        //    cancels the pending read and restores `current()` without re-reading.
        host.update(cx, |host, cx| {
            assert!(host.kept.begin(4, cx));
            assert!(host.kept.current().is_none());
            host.kept
                .force_waiting_elapsed_for_test(LOADING_REVEAL_DELAY);
            assert!(host.kept.waiting_shown());
            assert!(host.kept.controls_dimmed());

            assert!(!host.kept.begin(3, cx));
            assert!(!host.kept.is_waiting());
            assert!(!host.kept.waiting_shown());
            assert_eq!(host.kept.current().map(String::as_str), Some("page-3"));
        });

        // 4. `forget()` clears both shown and wanted.
        host.update(cx, |host, _| {
            host.kept.forget();
            assert!(host.kept.shown().is_none());
            assert!(host.kept.current().is_none());
            assert!(!host.kept.is_waiting());
        });
    }

    /// Architecture guard (`kept.md` check `b`):
    /// 1. `DelayedLoading` may only live in `ui/` (`motion.rs`, `kept.rs`) plus the short
    ///    allowlist of non-`Kept` owners below.
    /// 2. No new `enum` variant named `Loading` may appear outside `Kept` and the short
    ///    allowlist below.
    #[test]
    fn architecture_guard_no_new_delayed_loading_or_loading_enum_variants() {
        use std::path::Path;

        // Allowed files referencing `DelayedLoading` outside `src/ui/`:
        // - `viewport.rs`: document open (`opening_delay`), page-op job busy (`busy_loading`,
        //   `tab_busy_loading`), a locked Text Review (`review_loading`), saved scan choices
        //   (`scan_choices_loading`), and streaming search (`search_loading`; `search/mod.rs` is
        //   owned by an outside agent).
        // - `assistant/runtime.rs`: provider checking delay (`desktop/src/assistant/**` is owned
        //   by an outside stream).
        const ALLOWED_DELAYED_LOADING: &[&str] = &["viewport.rs", "assistant/runtime.rs"];

        // Allowed files declaring an `enum` variant named `Loading`:
        // - `scan/review.rs`: `LoadState::Loading` (owned by an outside agent per `kept.md` rule 3).
        const ALLOWED_LOADING_VARIANT: &[&str] = &["scan/review.rs"];

        fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let content = std::fs::read_to_string(&path).unwrap();
                    out.push((rel, content));
                }
            }
        }

        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src_root, &src_root, &mut files);

        let mut delayed_violations = Vec::new();
        let mut variant_violations = Vec::new();

        for (rel, content) in files {
            let in_ui = rel.starts_with("ui/");
            let allow_delayed = in_ui || ALLOWED_DELAYED_LOADING.contains(&rel.as_str());
            let allow_variant = ALLOWED_LOADING_VARIANT.contains(&rel.as_str());

            let mut enum_depth: usize = 0;
            let mut in_enum_header = false;
            for (line_no, raw) in content.lines().enumerate() {
                let code = raw.split("//").next().unwrap_or("").trim();
                if code.is_empty() {
                    continue;
                }
                if !allow_delayed && code.contains("DelayedLoading") {
                    delayed_violations.push(format!("{rel}:{}: {code}", line_no + 1));
                }
                if !allow_variant {
                    if enum_depth == 0
                        && (code.starts_with("enum ")
                            || code.contains(" enum ")
                            || code.starts_with("pub enum "))
                    {
                        in_enum_header = true;
                    }
                    if in_enum_header {
                        if let Some(pos) = code.find('{') {
                            in_enum_header = false;
                            enum_depth = 1;
                            let rest = &code[pos + 1..];
                            for ch in rest.chars() {
                                if ch == '{' {
                                    enum_depth += 1;
                                } else if ch == '}' {
                                    enum_depth = enum_depth.saturating_sub(1);
                                }
                            }
                            continue;
                        } else if code.contains(';') {
                            in_enum_header = false;
                        }
                    } else if enum_depth > 0 {
                        if enum_depth == 1
                            && let Some(rest) = code.strip_prefix("Loading")
                            && (rest.is_empty()
                                || rest.starts_with(',')
                                || rest.starts_with('(')
                                || rest.starts_with('{')
                                || rest.starts_with(' '))
                        {
                            variant_violations.push(format!("{rel}:{}: {code}", line_no + 1));
                        }
                        for ch in code.chars() {
                            if ch == '{' {
                                enum_depth += 1;
                            } else if ch == '}' {
                                enum_depth = enum_depth.saturating_sub(1);
                            }
                        }
                    }
                }
            }
        }

        assert!(
            delayed_violations.is_empty(),
            "DelayedLoading used outside ui/ and allowlist (use ui::Kept<K, T>):\n{}",
            delayed_violations.join("\n")
        );
        assert!(
            variant_violations.is_empty(),
            "Loading enum variant declared outside allowlist (use ui::Kept<K, T>):\n{}",
            variant_violations.join("\n")
        );
    }
}
