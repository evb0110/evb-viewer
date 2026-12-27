//! The single owner of memory release across all workspace windows (`Session`).
//!
//! Coordinates three triggers without idle-waking timers:
//! 1. Window minimized / fully hidden for `HIDDEN_WINDOW_RELEASE_DELAY` (one-shot, cancelled on restore).
//! 2. OS low-memory pressure notifications (immediate, throttled by `LOW_MEMORY_COOLDOWN`).
//! 3. Explicit manual "Free memory" requests from Task Manager.
mod pressure;

use super::{Session, workspaces};
use crate::{
    tiles,
    viewport::{self, ReleaseScope},
    workspace::window::WorkspaceHandle,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Entity, RenderImage, Window, WindowId};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

const MIB: u64 = 1 << 20;

/// Maximum GPU textures retired synchronously per window-loop turn so large
/// cache releases do not stall user clicks or repaints.
pub(crate) const GPU_DROP_BATCH_SIZE: usize = 16;

/// How long a window must remain hidden/minimized before releasing its
/// non-visible tiles and backing engine caches.
pub(crate) const HIDDEN_WINDOW_RELEASE_DELAY: Duration = Duration::from_secs(3);

/// Minimum interval between consecutive automatic low-memory releases.
pub(crate) const LOW_MEMORY_COOLDOWN: Duration = Duration::from_secs(5);

/// Upper bound for exponential backoff under lasting OS memory pressure.
pub(crate) const LOW_MEMORY_MAX_COOLDOWN: Duration = Duration::from_secs(120);

/// Quiet interval after which consecutive-pressure backoff resets.
pub(crate) const LOW_MEMORY_RECOVERY_RESET: Duration = Duration::from_secs(180);

/// Hysteresis margin above the low-memory threshold before resetting backoff.
const LOW_MEMORY_RECOVERY_HYSTERESIS: u64 = 128 * MIB;

/// Initial low-frequency check interval while speculative admission is
/// suppressed after a low-memory episode (never armed during normal idle use).
pub(crate) const SPECULATIVE_RECOVERY_CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum interval between bounded low-frequency recovery checks while
/// low-memory pressure persists (stopped immediately once recovered).
const SPECULATIVE_RECOVERY_MAX_CHECK_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct PendingGpuDrops {
    queue: Vec<Arc<RenderImage>>,
    task: Option<gpui::Task<()>>,
}

#[derive(Default)]
pub(crate) struct MemoryReleaser {
    pending_hidden: HashMap<WindowId, gpui::Task<()>>,
    /// One deferred low-memory re-check surviving the active cooldown so a
    /// lasting pressure episode is not missed while the OS waits for recovery.
    pending_deferred: Option<gpui::Task<()>>,
    /// One bounded low-frequency recovery check active ONLY while speculative
    /// read-ahead is suppressed after low memory; always `None` in normal use.
    pending_recovery: Option<gpui::Task<()>>,
    recovery_checks: u32,
    /// Per-window overflow GPU images awaiting bounded-batch `window.drop_image`.
    pending_gpu_drops: HashMap<WindowId, PendingGpuDrops>,
    last_low_memory: Option<Instant>,
    consecutive_low_memory: u32,
    quit_registered: bool,
    _pressure: Option<(pressure::Watcher, gpui::Task<()>)>,
    #[cfg(test)]
    pressure_probe: Option<std::rc::Rc<std::cell::Cell<bool>>>,
    #[cfg(test)]
    available_memory_probe: Option<std::rc::Rc<std::cell::Cell<Option<u64>>>>,
    #[cfg(test)]
    available_memory_probe_calls: Option<std::rc::Rc<std::cell::Cell<usize>>>,
    #[cfg(test)]
    on_memory_recovered: Option<std::rc::Rc<std::cell::Cell<usize>>>,
}

/// Schedules a one-shot release for `window` once it stays hidden for
/// `HIDDEN_WINDOW_RELEASE_DELAY`. Cancelled immediately on restore or close.
pub(crate) fn window_became_hidden(window: WindowId, cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    set_window_viewers_visible(window, false, cx);
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(HIDDEN_WINDOW_RELEASE_DELAY)
            .await;
        cx.update(|cx| {
            if cx.has_global::<Session>() {
                cx.global_mut::<Session>()
                    .memory
                    .pending_hidden
                    .remove(&window);
            }
            release_hidden_window(window, cx);
        });
    });
    cx.global_mut::<Session>()
        .memory
        .pending_hidden
        .insert(window, task);
}

/// Cancels any pending hidden-window release and restores visible-tab ledger
/// participation when `window` becomes visible again.
pub(crate) fn window_became_visible(window: WindowId, cx: &mut App) {
    if cx.has_global::<Session>() {
        cx.global_mut::<Session>()
            .memory
            .pending_hidden
            .remove(&window);
    }
    set_window_viewers_visible(window, true, cx);
}

fn set_window_viewers_visible(window: WindowId, visible: bool, cx: &mut App) {
    let Some(handle) = workspaces(cx)
        .into_iter()
        .find(|ws| ws.window_id() == window)
    else {
        return;
    };
    let Ok(ws) = handle.read(cx) else {
        return;
    };
    let viewers: Vec<Entity<viewport::Viewer>> = ws
        .agent_tabs()
        .1
        .into_iter()
        .map(|(_, _, _, viewer)| viewer.clone())
        .collect();
    for viewer in viewers {
        viewer.update(cx, |v, cx| v.set_window_visible(visible, cx));
    }
}

/// Cancels any pending hidden-window release and GPU drop batch when `window` closes.
pub(crate) fn window_closed(window: WindowId, cx: &mut App) {
    if cx.has_global::<Session>() {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.pending_hidden.remove(&window);
        mem.pending_gpu_drops.remove(&window);
    }
}

/// Releases all off-screen tiles, preview caches, and engine caches across
/// every tab in every window on an OS low-memory signal, keeping only visible
/// pages and leaving unsaved work and running jobs untouched.
///
/// If a signal arrives during the active backoff cooldown, retains ONE
/// deferred re-check that runs when the cooldown expires and acts only if
/// real pressure persists AND newly releasable caches exist.
pub(crate) fn notify_low_memory(cx: &mut App) -> u64 {
    if !cx.has_global::<Session>() {
        return 0;
    }
    let now = cx.background_executor().now();
    let (last, consecutive) = {
        let mem = &cx.global::<Session>().memory;
        (mem.last_low_memory, mem.consecutive_low_memory)
    };
    if let Some(wait) = remaining_low_memory_cooldown(last, consecutive, now) {
        if cx.global::<Session>().memory.pending_deferred.is_none() {
            let task = cx.spawn(async move |cx| {
                cx.background_executor().timer(wait).await;
                cx.update(|cx| {
                    let _ = run_deferred_low_memory(cx);
                });
            });
            cx.global_mut::<Session>().memory.pending_deferred = Some(task);
        }
        return 0;
    }
    {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.pending_deferred = None;
        if last.is_some_and(|prev| now.saturating_duration_since(prev) >= LOW_MEMORY_RECOVERY_RESET)
        {
            mem.consecutive_low_memory = 0;
        }
        mem.last_low_memory = Some(now);
        mem.consecutive_low_memory = mem.consecutive_low_memory.saturating_add(1);
    }
    release_all_windows(cx)
}

fn live_available_memory(_cx: &App) -> Option<u64> {
    #[cfg(test)]
    if let Some(session) = _cx.try_global::<Session>()
        && let Some(probe) = session.memory.available_memory_probe.as_ref()
    {
        if let Some(calls) = session.memory.available_memory_probe_calls.as_ref() {
            calls.set(calls.get().saturating_add(1));
        }
        return probe.get();
    }
    crate::ledger::host_available_memory()
}

fn recovery_check_delay(checks: u32, confirmation_remaining: Option<Duration>) -> Duration {
    if let Some(remaining) = confirmation_remaining
        && !remaining.is_zero()
    {
        return remaining;
    }
    let factor = 1u32.checked_shl(checks.min(2)).unwrap_or(4);
    SPECULATIVE_RECOVERY_CHECK_INTERVAL
        .saturating_mul(factor)
        .min(SPECULATIVE_RECOVERY_MAX_CHECK_INTERVAL)
}

fn finish_speculative_recovery(cx: &mut App) {
    if cx.has_global::<Session>() {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.pending_recovery = None;
        mem.recovery_checks = 0;
        mem.consecutive_low_memory = 0;
        #[cfg(test)]
        if let Some(counter) = mem.on_memory_recovered.as_ref() {
            counter.set(counter.get().saturating_add(1));
        }
    }
    for handle in workspaces(cx) {
        let Ok(ws) = handle.read(cx) else { continue };
        if !ws.window_is_visible() {
            continue;
        }
        let viewers: Vec<Entity<viewport::Viewer>> = ws
            .agent_tabs()
            .1
            .into_iter()
            .filter(|(_, _, shown, _)| *shown)
            .map(|(_, _, _, viewer)| viewer.clone())
            .collect();
        for viewer in viewers {
            viewer.update(cx, |v, cx| v.resume_speculative_read_ahead(cx));
        }
    }
}

fn schedule_speculative_recovery(cx: &mut App, replace_existing: bool) {
    if !cx.has_global::<Session>() || !viewport::is_speculative_suppressed(cx) {
        if cx.has_global::<Session>() {
            let mem = &mut cx.global_mut::<Session>().memory;
            mem.pending_recovery = None;
            mem.recovery_checks = 0;
        }
        return;
    }
    if !replace_existing && cx.global::<Session>().memory.pending_recovery.is_some() {
        return;
    }
    let checks = cx.global::<Session>().memory.recovery_checks;
    let remaining = viewport::speculative_recovery_remaining(cx);
    let delay = recovery_check_delay(checks, remaining);
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            check_speculative_recovery(cx);
        });
    });
    let mem = &mut cx.global_mut::<Session>().memory;
    mem.pending_recovery = Some(task);
    if remaining.is_none_or(|d| d.is_zero()) {
        mem.recovery_checks = mem.recovery_checks.saturating_add(1);
    }
}

fn sync_speculative_recovery(cx: &mut App, was_suppressed: bool, replace_existing: bool) {
    if !cx.has_global::<Session>() {
        return;
    }
    let still_suppressed = viewport::is_speculative_suppressed(cx);
    if was_suppressed && !still_suppressed {
        finish_speculative_recovery(cx);
    } else if still_suppressed {
        schedule_speculative_recovery(cx, replace_existing);
    } else {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.pending_recovery = None;
        mem.recovery_checks = 0;
    }
}

fn check_speculative_recovery(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    cx.global_mut::<Session>().memory.pending_recovery = None;
    let was_suppressed = viewport::is_speculative_suppressed(cx);
    if !was_suppressed {
        cx.global_mut::<Session>().memory.recovery_checks = 0;
        return;
    }
    let available = live_available_memory(cx);
    let _ = viewport::refresh_memory_budget_with(cx, available);
    sync_speculative_recovery(cx, was_suppressed, true);
}

fn is_pressure_still_active(cx: &mut App) -> bool {
    #[cfg(test)]
    if let Some(probe) = cx.global::<Session>().memory.pressure_probe.clone() {
        return probe.get();
    }
    let was_suppressed = viewport::is_speculative_suppressed(cx);
    let available = live_available_memory(cx);
    let total = crate::ledger::host_memory();
    let _ = viewport::refresh_memory_budget_with(cx, available);
    sync_speculative_recovery(cx, was_suppressed, false);
    if is_memory_low(available, total) {
        true
    } else {
        if has_memory_recovered(available, total) {
            cx.global_mut::<Session>().memory.consecutive_low_memory = 0;
        }
        false
    }
}

fn has_releasable_caches(cx: &App) -> bool {
    if crate::application::ahead::has_entries(cx) {
        return true;
    }
    for handle in workspaces(cx) {
        let Ok(ws) = handle.read(cx) else { continue };
        for (_, _, shown, viewer) in ws.agent_tabs().1 {
            let scope = if shown {
                ReleaseScope::KeepVisiblePage
            } else {
                ReleaseScope::DropAll
            };
            let v = viewer.read(cx);
            if v.has_releasable_caches(scope) || v.needs_engine_release() {
                return true;
            }
        }
    }
    false
}

fn run_deferred_low_memory(cx: &mut App) -> u64 {
    if !cx.has_global::<Session>() {
        return 0;
    }
    cx.global_mut::<Session>().memory.pending_deferred = None;
    if !is_pressure_still_active(cx) {
        return 0;
    }
    if !has_releasable_caches(cx) {
        return 0;
    }
    notify_low_memory(cx)
}

/// Explicit manual "Free memory" request from Task Manager.
pub(crate) fn release_memory_manual(cx: &mut App) -> u64 {
    crate::application::ahead::clear(cx);
    let _ = viewport::refresh_memory_budget(cx);
    let mut freed = 0u64;
    let mut released_readers = HashSet::new();
    let handles: Vec<WorkspaceHandle> = if cx.has_global::<Session>() {
        workspaces(cx)
    } else {
        cx.windows()
            .into_iter()
            .filter_map(WorkspaceHandle::of)
            .collect()
    };
    for handle in handles {
        let Ok(ws) = handle.read(cx) else { continue };
        let viewers: Vec<Entity<viewport::Viewer>> = ws
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, _, viewer)| viewer.clone())
            .collect();
        for viewer in viewers {
            freed = freed.saturating_add(viewer.update(cx, |v, cx| {
                let bytes = v.free_rebuildable_caches(cx);
                if let Some(key) = v.reader_key()
                    && released_readers.insert(key)
                {
                    v.request_engine_release();
                }
                bytes
            }));
        }
    }
    tiles::trim_allocator_async();
    freed
}

/// Checks live available host RAM during lifecycle events and triggers an
/// immediate low-memory release when free memory is below the pressure floor.
pub(crate) fn maybe_release_on_low_available(cx: &mut App) -> u64 {
    if !cx.has_global::<Session>() {
        return 0;
    }
    let was_suppressed = viewport::is_speculative_suppressed(cx);
    let available = live_available_memory(cx);
    let total = crate::ledger::host_memory();
    let _ = viewport::refresh_memory_budget_with(cx, available);
    sync_speculative_recovery(cx, was_suppressed, false);
    if is_memory_low(available, total) {
        notify_low_memory(cx)
    } else {
        if has_memory_recovered(available, total) {
            cx.global_mut::<Session>().memory.consecutive_low_memory = 0;
        }
        0
    }
}

/// Starts the platform's event-driven OS low-memory pressure watcher and
/// registers clean shutdown on app quit.
pub(crate) fn start_memory_pressure_watcher(cx: &mut App) {
    if !cx.has_global::<Session>() || cx.global::<Session>().memory._pressure.is_some() {
        return;
    }
    if !cx.global::<Session>().memory.quit_registered {
        cx.global_mut::<Session>().memory.quit_registered = true;
        cx.on_app_quit(|cx| {
            stop_memory_pressure_watcher(cx);
            async {}
        })
        .detach();
    }
    let (tx, mut rx) = mpsc::channel::<pressure::LowMemory>(2);
    let Some(watcher) = pressure::Watcher::start(tx) else {
        return;
    };
    let task = cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            cx.update(|cx| {
                let _ = notify_low_memory(cx);
            });
        }
    });
    cx.global_mut::<Session>().memory._pressure = Some((watcher, task));
}

/// Stops the OS low-memory pressure watcher and cancels any pending
/// hidden-window, deferred-pressure, recovery, and GPU-drop tasks cleanly on quit.
pub(crate) fn stop_memory_pressure_watcher(cx: &mut App) {
    if !cx.has_global::<Session>() {
        return;
    }
    let mem = &mut cx.global_mut::<Session>().memory;
    mem.pending_hidden.clear();
    mem.pending_deferred = None;
    mem.pending_recovery = None;
    mem.recovery_checks = 0;
    mem.pending_gpu_drops.clear();
    mem._pressure = None;
}

fn low_memory_threshold(total: Option<u64>) -> u64 {
    total.map_or(256 * MIB, |total| (total / 10).clamp(256 * MIB, 512 * MIB))
}

/// Whether live `available` host RAM is low enough to trigger immediate cache
/// shedding (`<= clamp(total / 10, 256 MiB, 512 MiB)`).
pub(crate) fn is_memory_low(available: Option<u64>, total: Option<u64>) -> bool {
    let Some(avail) = available else {
        return false;
    };
    avail <= low_memory_threshold(total)
}

fn has_memory_recovered(available: Option<u64>, total: Option<u64>) -> bool {
    let Some(avail) = available else {
        return false;
    };
    avail >= low_memory_threshold(total).saturating_add(LOW_MEMORY_RECOVERY_HYSTERESIS)
}

/// Exponential cooldown for consecutive pressure signals under lasting low memory
/// (`5 s -> 15 s -> 45 s -> 120 s` cap).
pub(crate) fn low_memory_cooldown(consecutive: u32) -> Duration {
    match consecutive {
        0 => Duration::ZERO,
        1 => LOW_MEMORY_COOLDOWN,
        2 => Duration::from_secs(15),
        3 => Duration::from_secs(45),
        _ => LOW_MEMORY_MAX_COOLDOWN,
    }
}

/// Throttles repeated low-memory releases so pressure bursts cannot thrash.
#[cfg(test)]
pub(crate) fn should_trigger_low_memory(last: Option<Instant>, now: Instant) -> bool {
    should_trigger_low_memory_with_backoff(last, 1, now)
}

pub(crate) fn remaining_low_memory_cooldown(
    last: Option<Instant>,
    consecutive: u32,
    now: Instant,
) -> Option<Duration> {
    let previous = last?;
    let elapsed = now.saturating_duration_since(previous);
    if elapsed >= LOW_MEMORY_RECOVERY_RESET {
        return None;
    }
    let cooldown = low_memory_cooldown(consecutive);
    cooldown.checked_sub(elapsed).filter(|wait| !wait.is_zero())
}

#[cfg(test)]
pub(crate) fn should_trigger_low_memory_with_backoff(
    last: Option<Instant>,
    consecutive: u32,
    now: Instant,
) -> bool {
    remaining_low_memory_cooldown(last, consecutive, now).is_none()
}

async fn yield_to_window_loop() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

/// Retires up to `GPU_DROP_BATCH_SIZE` GPU images immediately on `window` and
/// drains any remainder in bounded batches on subsequent window-loop turns.
fn retire_window_images(
    handle: WorkspaceHandle,
    images: Vec<Arc<RenderImage>>,
    window: &mut Window,
    cx: &mut App,
) {
    if images.is_empty() {
        return;
    }
    let mut seen = HashSet::with_capacity(images.len());
    let mut unique: Vec<Arc<RenderImage>> = images
        .into_iter()
        .filter(|img| seen.insert(Arc::as_ptr(img) as usize))
        .collect();
    let immediate = unique.len().min(GPU_DROP_BATCH_SIZE);
    for image in unique.drain(..immediate) {
        let _ = window.drop_image(image);
    }
    if unique.is_empty() || !cx.has_global::<Session>() {
        return;
    }
    let window_id = handle.window_id();
    let needs_spawn = {
        let entry = cx
            .global_mut::<Session>()
            .memory
            .pending_gpu_drops
            .entry(window_id)
            .or_default();
        entry.queue.extend(unique);
        entry.task.is_none()
    };
    if !needs_spawn {
        return;
    }
    let task = cx.spawn(async move |cx| {
        loop {
            yield_to_window_loop().await;
            let keep_going = cx.update(|cx| {
                if !cx.has_global::<Session>() {
                    return false;
                }
                let batch = {
                    let Some(pending) = cx
                        .global_mut::<Session>()
                        .memory
                        .pending_gpu_drops
                        .get_mut(&window_id)
                    else {
                        return false;
                    };
                    let take = pending.queue.len().min(GPU_DROP_BATCH_SIZE);
                    pending.queue.drain(..take).collect::<Vec<_>>()
                };
                if batch.is_empty() {
                    cx.global_mut::<Session>()
                        .memory
                        .pending_gpu_drops
                        .remove(&window_id);
                    return false;
                }
                let dropped = handle.update(cx, |_, window, _| {
                    for image in batch {
                        let _ = window.drop_image(image);
                    }
                });
                if dropped.is_err() {
                    cx.global_mut::<Session>()
                        .memory
                        .pending_gpu_drops
                        .remove(&window_id);
                    return false;
                }
                let remaining = cx
                    .global::<Session>()
                    .memory
                    .pending_gpu_drops
                    .get(&window_id)
                    .is_some_and(|pending| !pending.queue.is_empty());
                if !remaining {
                    cx.global_mut::<Session>()
                        .memory
                        .pending_gpu_drops
                        .remove(&window_id);
                }
                remaining
            });
            if !keep_going {
                break;
            }
        }
    });
    if let Some(pending) = cx
        .global_mut::<Session>()
        .memory
        .pending_gpu_drops
        .get_mut(&window_id)
    {
        pending.task = Some(task);
    }
}

fn release_hidden_window(window_id: WindowId, cx: &mut App) -> u64 {
    let all = workspaces(cx);
    let Some(target) = all.iter().copied().find(|ws| ws.window_id() == window_id) else {
        return 0;
    };
    if target.read(cx).is_ok_and(|ws| ws.window_is_visible()) {
        return 0;
    }

    // Never release a backing engine process while another visible window is
    // actively displaying the same document.
    let mut visible_readers = HashSet::new();
    let mut any_other_visible = false;
    for other in &all {
        if other.window_id() == window_id {
            continue;
        }
        let Ok(ws) = other.read(cx) else { continue };
        if !ws.window_is_visible() {
            continue;
        }
        any_other_visible = true;
        for (_, _, shown, viewer) in ws.agent_tabs().1 {
            if shown && let Some(key) = viewer.read(cx).reader_key() {
                visible_readers.insert(key);
            }
        }
    }
    if !any_other_visible {
        crate::application::ahead::clear(cx);
    }

    let mut freed = 0u64;
    let mut released_any_reader = false;
    let mut released_readers = HashSet::new();
    let _ = target.update(cx, |ws, window, cx| {
        if ws.window_is_visible() {
            return;
        }
        let tabs: Vec<(bool, Entity<viewport::Viewer>)> = ws
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, shown, viewer)| (shown, viewer.clone()))
            .collect();
        // Keep active-pane engine caches warm on normal minimize/hide so
        // returning and zooming or reading never pays a cold re-decode penalty.
        // Background tabs still release both tiles and backing engine caches
        // unless shared with a visible window or an active tab.
        let mut protected_readers = visible_readers;
        for (shown, viewer) in &tabs {
            if *shown && let Some(key) = viewer.read(cx).reader_key() {
                protected_readers.insert(key);
            }
        }
        let mut gpu_to_drop = Vec::new();
        for (shown, viewer) in tabs {
            let scope = if shown {
                ReleaseScope::KeepVisibleAndAhead
            } else {
                ReleaseScope::DropAll
            };
            freed = freed.saturating_add(viewer.update(cx, |v, _| {
                let (bytes, retired) = v.release_for_memory(scope, true, true);
                gpu_to_drop.extend(retired);
                if !shown
                    && let Some(key) = v.reader_key()
                    && !protected_readers.contains(&key)
                    && released_readers.insert(key)
                    && v.request_engine_release_if_needed()
                {
                    released_any_reader = true;
                }
                bytes
            }));
        }
        retire_window_images(target, gpu_to_drop, window, cx);
    });
    if freed > 0 || released_any_reader {
        tiles::trim_allocator_async();
    }
    freed
}

fn release_all_windows(cx: &mut App) -> u64 {
    crate::application::ahead::clear(cx);
    let available = live_available_memory(cx);
    let _ = viewport::refresh_memory_budget_with(cx, available);
    let _ = viewport::note_low_memory_pressure(cx);
    schedule_speculative_recovery(cx, false);
    let mut freed = 0u64;
    let mut released_any_reader = false;
    let mut released_readers = HashSet::new();
    for handle in workspaces(cx) {
        let _ = handle.update(cx, |ws, window, cx| {
            let hidden_window = !ws.window_is_visible();
            let tabs: Vec<(bool, Entity<viewport::Viewer>)> = ws
                .agent_tabs()
                .1
                .into_iter()
                .map(|(_, _, shown, viewer)| (shown, viewer.clone()))
                .collect();
            let mut gpu_to_drop = Vec::new();
            for (shown, viewer) in tabs {
                let scope = if shown {
                    ReleaseScope::KeepVisiblePage
                } else {
                    ReleaseScope::DropAll
                };
                freed = freed.saturating_add(viewer.update(cx, |v, _| {
                    let (bytes, retired) = v.release_for_memory(scope, hidden_window, true);
                    gpu_to_drop.extend(retired);
                    if let Some(key) = v.reader_key()
                        && released_readers.insert(key)
                        && v.request_engine_release_if_needed()
                    {
                        released_any_reader = true;
                    }
                    bytes
                }));
            }
            retire_window_images(handle, gpu_to_drop, window, cx);
        });
    }
    if freed > 0 || released_any_reader {
        tiles::trim_allocator_async();
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout::PageBox,
        pilot_edit::{NoteDraft, PilotEdit},
        workspace::{
            document::SharedDocument,
            session::{Session, register, tests::test_session, workspaces},
            window::{self, Seed},
        },
    };
    use gpui::{AppContext, WindowVisibility};

    fn letter_page() -> PageBox {
        PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        }
    }

    fn draw_window(window: gpui::AnyWindowHandle, cx: &mut gpui::TestAppContext) {
        let mut view = gpui::VisualTestContext::from_window(window, cx);
        view.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn hidden_window_releases_non_visible_tiles_and_engine_caches_without_blank_restore(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let paths: Vec<_> = (1..=3)
            .map(|i| {
                let path = dir.path().join(format!("doc-{i}.pdf"));
                std::fs::write(&path, format!("%PDF-1.4\n%{i}\n")).unwrap();
                path
            })
            .collect();

        cx.update(|cx| {
            let options = test_session(cx);
            let seeds: Vec<Seed> = paths
                .iter()
                .map(|path| {
                    let opened = cx
                        .global::<Session>()
                        .readers
                        .inert_pdf_pages(path.clone(), vec![page; 5]);
                    Seed::opened(Ok(opened))
                })
                .collect();
            window::open(options, seeds, None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);

        // Draw so the active tab (tab 3, last inserted) plans and paints its visible page,
        // then seed visible + off-screen tiles and preview caches on all three tabs.
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let (active_viewer, inactive_viewers) = cx.update(|cx| {
            handle
                .update(cx, |ws, _, cx| {
                    let active = ws.active_viewer().cloned().unwrap();
                    let all: Vec<_> = ws
                        .agent_tabs()
                        .1
                        .into_iter()
                        .map(|(_, _, _, v)| v.clone())
                        .collect();
                    assert_eq!(all.len(), 3);
                    for viewer in &all {
                        viewer.update(cx, |v, cx| {
                            v.seed_memory_test_tiles_for_test(&[3, 4, 5], 128 * 1024, cx);
                        });
                    }
                    let inactive: Vec<_> = all.into_iter().filter(|v| *v != active).collect();
                    (active, inactive)
                })
                .unwrap()
        });
        assert_eq!(inactive_viewers.len(), 2);

        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let active_used_before = cx.read(|cx| active_viewer.read(cx).ledger_used_for_test());
        let active_tiles_before = cx.read(|cx| active_viewer.read(cx).tile_count_for_test());
        assert!(cx.read(|cx| {
            active_viewer
                .read(cx)
                .current_page_reveal_complete_for_test()
        }));
        assert!(
            active_tiles_before >= 4,
            "expected visible + off-screen tiles"
        );

        // Short hide (< HIDDEN_WINDOW_RELEASE_DELAY) followed by restore cancels release.
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Visible);
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).reader_release_count_for_test()),
            0,
            "short hide cancelled before delay must not release engine caches"
        );

        // Hide longer than HIDDEN_WINDOW_RELEASE_DELAY: release runs once.
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_millis(500));
        cx.run_until_parked();

        for inactive in &inactive_viewers {
            assert_eq!(
                cx.read(|cx| inactive.read(cx).tile_count_for_test()),
                0,
                "hidden background tab must release all tiles"
            );
            assert_eq!(
                cx.read(|cx| inactive.read(cx).ledger_used_for_test()),
                0,
                "hidden background tab must release full ledger charge"
            );
            assert_eq!(
                cx.read(|cx| inactive.read(cx).preview_memory_bytes_for_test()),
                0
            );
            assert_eq!(
                cx.read(|cx| inactive.read(cx).reader_release_count_for_test()),
                1,
                "background tab engine caches must be released"
            );
        }

        let active_used_after = cx.read(|cx| active_viewer.read(cx).ledger_used_for_test());
        assert!(
            active_used_after < active_used_before,
            "active tab must shed off-screen tiles ({active_used_after} < {active_used_before})"
        );
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).preview_memory_bytes_for_test()),
            0
        );
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).reader_release_count_for_test()),
            0,
            "active tab engine stays warm on normal minimize so return + zoom never slows down"
        );
        assert!(
            cx.read(|cx| active_viewer
                .read(cx)
                .current_page_reveal_complete_for_test()),
            "visible page tiles must remain ready while hidden so restore never flashes blank"
        );

        // Restore window: Frame 1 must show the complete sharp page immediately.
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Visible);
        cx.run_until_parked();
        draw_window(handle.window(), cx);
        assert!(
            cx.read(|cx| active_viewer
                .read(cx)
                .current_page_reveal_complete_for_test()),
            "first frame after restoring must show the sharp page with no blank flash"
        );
    }

    #[gpui::test]
    fn hidden_window_does_not_release_reader_shown_in_another_visible_window(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let shared_path = dir.path().join("shared.pdf");
        let other_path = dir.path().join("other.pdf");
        std::fs::write(&shared_path, b"%PDF-1.4\n%shared\n").unwrap();
        std::fs::write(&other_path, b"%PDF-1.4\n%other\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let readers = cx.global::<Session>().readers.clone();
            let opened_shared1 = readers.inert_pdf_pages(shared_path.clone(), vec![page; 3]);
            let opened_other = readers.inert_pdf_pages(other_path.clone(), vec![page; 3]);
            let opened_shared2 =
                crate::viewport::Opened::open(shared_path.clone(), None, readers, None).unwrap();
            // Window 1 has `shared.pdf` as an inactive background tab (`other.pdf` is active).
            // Window 2 displays `shared.pdf` as its active visible tab.
            window::open(
                options.clone(),
                vec![
                    Seed::opened(Ok(opened_shared1)),
                    Seed::opened(Ok(opened_other)),
                ],
                None,
                cx,
            );
            window::open(options, vec![Seed::opened(Ok(opened_shared2))], None, cx);
        });
        cx.run_until_parked();
        let handles = cx.read(workspaces);
        assert_eq!(handles.len(), 2);

        let viewer1_bg = cx.read(|cx| {
            handles[0]
                .read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .find_map(|(_, _, shown, v)| (!shown).then_some(v.clone()))
                .unwrap()
        });
        let viewer2 = cx.read(|cx| {
            handles[1]
                .read(cx)
                .unwrap()
                .active_viewer()
                .cloned()
                .unwrap()
        });
        assert!(
            cx.read(|cx| viewer1_bg.read(cx).shares_reader_for_test(viewer2.read(cx))),
            "both windows must share one backing Reader"
        );

        // Hide window 1 while window 2 remains visible showing `shared.pdf`.
        cx.simulate_window_visibility_change(handles[0].window(), WindowVisibility::Hidden);
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| viewer1_bg.read(cx).reader_release_count_for_test()),
            0,
            "must not release a reader still displayed in another visible window"
        );

        // Now hide window 2, restore and re-hide window 1: once no visible window
        // shows `shared.pdf`, hiding window 1 releases the background tab's engine caches.
        cx.simulate_window_visibility_change(handles[1].window(), WindowVisibility::Hidden);
        cx.simulate_window_visibility_change(handles[0].window(), WindowVisibility::Visible);
        cx.simulate_window_visibility_change(handles[0].window(), WindowVisibility::Hidden);
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| viewer1_bg.read(cx).reader_release_count_for_test()),
            1,
            "once no visible window displays the shared reader, background tab release fires"
        );
    }

    #[gpui::test]
    fn system_low_memory_releases_all_tabs_keeping_only_visible_and_preserving_unsaved_work(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let paths: Vec<_> = (1..=3)
            .map(|i| {
                let path = dir.path().join(format!("lowmem-{i}.pdf"));
                std::fs::write(&path, format!("%PDF-1.4\n%lowmem-{i}\n")).unwrap();
                path
            })
            .collect();

        let shared_active = cx.update(|cx| {
            let options = test_session(cx);
            let mut seeds = Vec::new();
            let mut active_shared = None;
            for (index, path) in paths.iter().enumerate() {
                let opened = cx
                    .global::<Session>()
                    .readers
                    .inert_pdf_pages(path.clone(), vec![page; 5]);
                let mut seed = Seed::opened(Ok(opened));
                if index == 2 {
                    // Last seed becomes active tab: attach dirty edit + open sticky note draft.
                    let revision = crate::engine::file_revision(path).unwrap();
                    let mut edits = PilotEdit::new(path.clone(), None);
                    edits.import(vec![], &revision).unwrap();
                    let mut sticky = NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
                    sticky.text = "Committed unsaved annotation".into();
                    edits.accept_sticky(sticky).unwrap();
                    assert!(edits.dirty());
                    let shared =
                        cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
                    register(&shared, cx);
                    active_shared = Some(shared.clone());

                    let mut open_draft =
                        NoteDraft::sticky(0, page, [60., 200.], "#ffd400").unwrap();
                    open_draft.text = "Open note draft".into();
                    seed.tab.shared = Some(shared);
                    seed.tab.note = Some(open_draft);
                }
                seeds.push(seed);
            }
            window::open(options, seeds, None, cx);
            active_shared.unwrap()
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);

        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let (active_viewer, inactive_viewers) = cx.update(|cx| {
            handle
                .update(cx, |ws, _, cx| {
                    let active = ws.active_viewer().cloned().unwrap();
                    let all: Vec<_> = ws
                        .agent_tabs()
                        .1
                        .into_iter()
                        .map(|(_, _, _, v)| v.clone())
                        .collect();
                    for viewer in &all {
                        viewer.update(cx, |v, cx| {
                            v.seed_memory_test_tiles_for_test(&[3, 4, 5], 128 * 1024, cx);
                        });
                    }
                    let inactive: Vec<_> = all.into_iter().filter(|v| *v != active).collect();
                    (active, inactive)
                })
                .unwrap()
        });

        let active_used_before = cx.read(|cx| active_viewer.read(cx).ledger_used_for_test());

        // Trigger OS low-memory pressure immediately.
        let freed = cx.update(notify_low_memory);
        assert!(freed > 0, "low-memory signal must free off-screen caches");

        for inactive in &inactive_viewers {
            assert_eq!(cx.read(|cx| inactive.read(cx).tile_count_for_test()), 0);
            assert_eq!(cx.read(|cx| inactive.read(cx).ledger_used_for_test()), 0);
            assert_eq!(
                cx.read(|cx| inactive.read(cx).reader_release_count_for_test()),
                1
            );
        }
        let active_used_after = cx.read(|cx| active_viewer.read(cx).ledger_used_for_test());
        assert!(active_used_after < active_used_before);
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).reader_release_count_for_test()),
            1
        );
        assert!(
            cx.read(|cx| active_viewer
                .read(cx)
                .current_page_reveal_complete_for_test()),
            "visible page must stay intact under low memory"
        );

        // Unsaved edits and open sticky-note draft must remain intact.
        assert!(cx.read(|cx| shared_active.read(cx).dirty()));
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).live_edits_count_for_test()),
            1
        );
        assert_eq!(
            cx.read(|cx| active_viewer
                .read(cx)
                .note_draft(cx)
                .map(|draft| draft.text)),
            Some("Open note draft".to_owned())
        );

        // Immediate repeat is throttled by LOW_MEMORY_COOLDOWN.
        let repeat_freed = cx.update(notify_low_memory);
        assert_eq!(repeat_freed, 0);
        assert_eq!(
            cx.read(|cx| active_viewer.read(cx).reader_release_count_for_test()),
            1
        );
    }

    #[test]
    fn low_memory_pressure_threshold_and_cooldown_prevent_storms() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert!(is_memory_low(Some(180 * MIB), Some(2 * GIB)));
        assert!(!is_memory_low(Some(600 * MIB), Some(2 * GIB)));
        assert!(is_memory_low(Some(200 * MIB), Some(16 * GIB)));
        assert!(!is_memory_low(Some(2 * GIB), Some(16 * GIB)));
        assert!(!is_memory_low(None, Some(2 * GIB)));

        let now = Instant::now();
        assert!(should_trigger_low_memory(None, now));
        assert!(!should_trigger_low_memory(
            Some(now - Duration::from_secs(1)),
            now
        ));
        assert!(should_trigger_low_memory(
            Some(now - LOW_MEMORY_COOLDOWN - Duration::from_millis(1)),
            now
        ));

        // Exponential backoff under lasting pressure prevents 5-second thrashing.
        assert_eq!(low_memory_cooldown(0), Duration::ZERO);
        assert_eq!(low_memory_cooldown(1), LOW_MEMORY_COOLDOWN);
        assert_eq!(low_memory_cooldown(2), Duration::from_secs(15));
        assert_eq!(low_memory_cooldown(3), Duration::from_secs(45));
        assert_eq!(low_memory_cooldown(4), LOW_MEMORY_MAX_COOLDOWN);
        assert_eq!(low_memory_cooldown(10), LOW_MEMORY_MAX_COOLDOWN);
        assert!(!should_trigger_low_memory_with_backoff(
            Some(now - Duration::from_secs(10)),
            2,
            now
        ));
        assert!(should_trigger_low_memory_with_backoff(
            Some(now - Duration::from_secs(16)),
            2,
            now
        ));
        assert!(should_trigger_low_memory_with_backoff(
            Some(now - LOW_MEMORY_RECOVERY_RESET),
            10,
            now
        ));
    }

    #[gpui::test]
    fn hidden_window_incurs_zero_wakes_on_release_reply_and_blocks_preview_warming(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("quiet-hidden.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%quiet\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 5]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[3, 4], 64 * 1024, cx);
            });
        });

        // Hide the window: viewer immediately marks itself hidden, cancels timers,
        // and blocks preview warming.
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.run_until_parked();
        assert!(!cx.read(|cx| viewer.read(cx).window_visible_for_test()));
        assert!(!cx.read(|cx| viewer.read(cx).has_rest_watch_for_test()));
        assert!(!cx.read(|cx| viewer.read(cx).has_preview_warm_task_for_test()));
        assert!(!cx.read(|cx| viewer.read(cx).can_schedule_preview_warm_for_test(cx)));

        // Advance past release delay and deliver Reply::Released while hidden.
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_millis(500));
        cx.run_until_parked();
        let notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let notifies_ref = notifies.clone();
        let _sub = cx.update(|cx| {
            cx.observe(&viewer, move |_, _| {
                notifies_ref.set(notifies_ref.get() + 1);
            })
        });
        let renders_before = cx.read(|cx| viewer.read(cx).render_count_for_test());
        cx.update(|cx| {
            viewer.update(cx, |v, cx| v.deliver_release_reply_for_test(cx));
        });
        cx.run_until_parked();
        let renders_after = cx.read(|cx| viewer.read(cx).render_count_for_test());
        assert_eq!(
            notifies.get(),
            0,
            "Reply::Released must not call cx.notify() on a hidden window"
        );
        assert_eq!(
            renders_after, renders_before,
            "Reply::Released must not repaint or wake a hidden window"
        );
        assert!(!cx.read(|cx| viewer.read(cx).has_rest_watch_for_test()));
    }

    #[gpui::test]
    fn hidden_window_mid_transition_preserves_held_frame_and_scroll_state(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("transition.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%transition\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 5]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[3, 4], 64 * 1024, cx);
            });
        });
        draw_window(handle.window(), cx);
        cx.run_until_parked();
        cx.update(|cx| {
            viewer.update(cx, |v, _| {
                v.set_scroll_for_test(2, 12.5, 420.0);
                v.seed_incomplete_transition_for_test();
            });
        });
        assert!(cx.read(|cx| viewer.read(cx).has_last_complete_frame_for_test()));

        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_millis(500));
        cx.run_until_parked();

        // Transition stand-in must remain intact while the new tiles are incomplete,
        // and scroll/page place must be untouched across hide + low memory + restore.
        assert!(
            cx.read(|cx| viewer.read(cx).has_last_complete_frame_for_test()),
            "mid-transition hidden release must keep last_complete_frame until sharp tiles land"
        );
        let _ = cx.update(notify_low_memory);
        assert!(cx.read(|cx| viewer.read(cx).has_last_complete_frame_for_test()));
        assert_eq!(
            cx.read(|cx| viewer.read(cx).view_state_for_test()),
            (2, 12.5, 420.0)
        );
    }

    #[gpui::test]
    fn lasting_low_memory_pressure_backs_off_and_skips_redundant_engine_releases(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path1 = dir.path().join("lasting-1.pdf");
        let path2 = dir.path().join("lasting-2.pdf");
        std::fs::write(&path1, b"%PDF-1.4\n%l1\n").unwrap();
        std::fs::write(&path2, b"%PDF-1.4\n%l2\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let readers = cx.global::<Session>().readers.clone();
            let opened1 = readers.inert_pdf_pages(path1.clone(), vec![page; 4]);
            let opened2 = readers.inert_pdf_pages(path2.clone(), vec![page; 4]);
            window::open(options.clone(), vec![Seed::opened(Ok(opened1))], None, cx);
            window::open(options, vec![Seed::opened(Ok(opened2))], None, cx);
        });
        cx.run_until_parked();
        let handles = cx.read(workspaces);
        assert_eq!(handles.len(), 2);
        for handle in &handles {
            draw_window(handle.window(), cx);
        }
        cx.run_until_parked();

        let viewers: Vec<_> = handles
            .iter()
            .map(|h| cx.read(|cx| h.read(cx).unwrap().active_viewer().cloned().unwrap()))
            .collect();
        for viewer in &viewers {
            cx.update(|cx| {
                viewer.update(cx, |v, cx| {
                    v.seed_memory_test_tiles_for_test(&[3, 4], 64 * 1024, cx);
                });
            });
        }
        for handle in &handles {
            draw_window(handle.window(), cx);
        }
        cx.run_until_parked();
        // Let the one-shot navigation-settle debounce finish before entering
        // the idle low-memory loop so it does not repaint after the first release.
        cx.executor()
            .advance_clock(crate::workspace::navigation::SETTLE + Duration::from_millis(100));
        cx.run_until_parked();

        // First pressure signal releases both windows once.
        let freed1 = cx.update(notify_low_memory);
        assert!(freed1 > 0);
        for viewer in &viewers {
            assert_eq!(
                cx.read(|cx| viewer.read(cx).reader_release_count_for_test()),
                1
            );
            assert!(cx.read(|cx| viewer.read(cx).current_page_reveal_complete_for_test()));
        }

        // Repeated pressure signals under lasting low memory must NOT trigger
        // redundant engine releases while idle (no release/reload loop).
        for step in [6, 16, 50, 130] {
            cx.executor().advance_clock(Duration::from_secs(step));
            let freed_again = cx.update(notify_low_memory);
            assert_eq!(freed_again, 0);
            for viewer in &viewers {
                assert_eq!(
                    cx.read(|cx| viewer.read(cx).reader_release_count_for_test()),
                    1,
                    "idle already-released reader must not receive redundant Work::Release after {step}s"
                );
            }
        }
    }

    #[gpui::test]
    fn pressure_watcher_stops_cleanly_on_quit_and_cancels_pending_hidden_releases(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("quit.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%quit\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 3]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
            start_memory_pressure_watcher(cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());

        assert!(cx.read(|cx| cx.global::<Session>().memory.quit_registered));
        assert!(cx.read(|cx| cx.global::<Session>().memory._pressure.is_some()));

        // Hide window (arms pending_hidden timer), then run quit cleanup before delay elapses.
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.run_until_parked();
        assert!(!cx.read(|cx| cx.global::<Session>().memory.pending_hidden.is_empty()));

        cx.update(stop_memory_pressure_watcher);
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_hidden.is_empty()));
        assert!(cx.read(|cx| cx.global::<Session>().memory._pressure.is_none()));

        cx.executor()
            .advance_clock(HIDDEN_WINDOW_RELEASE_DELAY + Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| viewer.read(cx).reader_release_count_for_test()),
            0,
            "quit cleanup must cancel pending hidden-window release timers"
        );
    }

    #[gpui::test]
    fn deferred_low_memory_request_survives_cooldown_and_rechecks_pressure_and_caches(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("deferred.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%deferred\n").unwrap();

        let pressure = std::rc::Rc::new(std::cell::Cell::new(true));
        cx.update(|cx| {
            let options = test_session(cx);
            cx.global_mut::<Session>().memory.pressure_probe = Some(pressure.clone());
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 10]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(crate::workspace::navigation::SETTLE + Duration::from_millis(100));
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[3, 4], 64 * 1024, cx);
            });
        });

        // First pressure signal fires immediately and starts the 5s cooldown.
        assert!(cx.update(notify_low_memory) > 0);
        assert_eq!(
            cx.read(|cx| viewer.read(cx).reader_release_count_for_test()),
            1
        );

        // Second pressure signal during cooldown schedules ONE deferred re-check.
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(cx.update(notify_low_memory), 0);
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_some()));

        // Case A: pressure recovers before cooldown expires -> deferred check skips
        // release even when new off-screen caches exist.
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[5, 6], 64 * 1024, cx);
            });
        });
        cx.run_until_parked();
        let used_with_new_tiles = cx.read(|cx| viewer.read(cx).ledger_used_for_test());
        pressure.set(false);
        cx.executor().advance_clock(LOW_MEMORY_COOLDOWN);
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_none()));
        assert_eq!(
            cx.read(|cx| viewer.read(cx).reader_release_count_for_test()),
            1,
            "recovered pressure must skip deferred engine release"
        );
        assert!(
            cx.read(|cx| viewer
                .read(cx)
                .has_releasable_caches(ReleaseScope::KeepVisiblePage)),
            "recovered pressure must keep newly seeded off-screen caches"
        );
        assert_eq!(
            cx.read(|cx| viewer.read(cx).ledger_used_for_test()),
            used_with_new_tiles,
            "recovered pressure must skip deferred release"
        );

        // Trigger a fresh immediate release (cooldown elapsed) to clear [5, 6].
        pressure.set(true);
        assert!(cx.update(notify_low_memory) > 0);
        let used_clean = cx.read(|cx| viewer.read(cx).ledger_used_for_test());

        // Case B: pressure persists during next cooldown (15s), NO new caches exist
        // -> deferred check runs after 15s and skips because nothing is releasable.
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(cx.update(notify_low_memory), 0);
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_some()));
        let consecutive_before = cx.read(|cx| cx.global::<Session>().memory.consecutive_low_memory);
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_none()));
        assert_eq!(
            cx.read(|cx| cx.global::<Session>().memory.consecutive_low_memory),
            consecutive_before,
            "deferred check with no newly releasable caches must not run a redundant release"
        );
        assert_eq!(
            cx.read(|cx| viewer.read(cx).ledger_used_for_test()),
            used_clean
        );

        // Case C: pressure persists during cooldown AND new off-screen tiles accumulate
        // -> deferred check runs after cooldown and frees them while keeping visible page intact.
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[7, 8], 64 * 1024, cx);
            });
        });
        assert!(cx.update(notify_low_memory) > 0);
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(cx.update(notify_low_memory), 0);
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[9, 10], 64 * 1024, cx);
            });
        });
        let used_before_deferred = cx.read(|cx| viewer.read(cx).ledger_used_for_test());
        assert!(used_before_deferred > used_clean);
        cx.executor().advance_clock(Duration::from_secs(45));
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_none()));
        assert!(
            cx.read(|cx| viewer.read(cx).ledger_used_for_test()) < used_before_deferred,
            "deferred check under lasting pressure must release newly accumulated caches"
        );
        assert!(
            cx.read(|cx| viewer.read(cx).current_page_reveal_complete_for_test()),
            "visible page must stay sharp and complete after deferred release"
        );
    }

    #[gpui::test]
    fn retired_gpu_images_drain_in_bounded_batches_on_window_thread(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("batches.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%batches\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 35]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        // Seed > GPU_DROP_BATCH_SIZE off-screen tiles (25 pages = 25 retired RenderImages).
        let offscreen_pages: Vec<u32> = (3..=27).collect();
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&offscreen_pages, 32 * 1024, cx);
            });
        });

        let freed = cx.update(notify_low_memory);
        assert!(freed > 0);
        // Immediate synchronous drop is bounded to GPU_DROP_BATCH_SIZE (16); the
        // overflow stays queued for bounded window-loop batches.
        let queued_immediately = cx.read(|cx| {
            cx.global::<Session>()
                .memory
                .pending_gpu_drops
                .get(&handle.window_id())
                .map_or(0, |pending| pending.queue.len())
        });
        assert!(
            queued_immediately >= offscreen_pages.len() - GPU_DROP_BATCH_SIZE,
            "expected overflow GPU images queued for bounded batching, got {queued_immediately}"
        );

        // Window loop drains the remaining batches to zero cleanly.
        cx.run_until_parked();
        assert!(
            cx.read(|cx| cx.global::<Session>().memory.pending_gpu_drops.is_empty()),
            "bounded GPU drop queue must drain completely on the window loop"
        );
    }

    #[gpui::test]
    fn disk_backed_preview_cache_names_do_not_retrigger_deferred_pressure_release(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("disk-preview.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%disk\n").unwrap();

        cx.update(|cx| {
            let options = test_session(cx);
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 6]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[3, 4], 32 * 1024, cx);
                v.seed_disk_preview_cache_page_for_test(dir.path(), 2);
            });
        });

        // First pressure release drops off-screen tiles and in-memory JPEG bytes,
        // intentionally keeping the disk-backed preview page index intact.
        assert!(cx.update(notify_low_memory) > 0);
        cx.run_until_parked();

        // Disk-backed page index names alone must NOT count as newly releasable
        // caches during a deferred pressure recheck.
        assert!(
            !cx.read(|cx| viewer
                .read(cx)
                .has_releasable_caches(ReleaseScope::KeepVisiblePage)),
            "disk-backed preview_cached_pages index must not count as releasable RAM"
        );
    }

    #[gpui::test]
    fn speculative_read_ahead_recovers_in_single_tab_without_switching_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("single-tab-recover.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%recover\n").unwrap();

        let available = std::rc::Rc::new(std::cell::Cell::new(Some(8 * GIB)));
        let recovered_calls = std::rc::Rc::new(std::cell::Cell::new(0usize));

        cx.update(|cx| {
            let mut options = test_session(cx);
            options.memory = None;
            viewport::install_memory_pool_for_test(
                crate::ledger::Pool::for_mode_with_available(
                    crate::shell::settings::PerformanceMode::Auto,
                    Some(16 * GIB),
                    Some(8 * GIB),
                    None,
                ),
                cx,
            );
            let mem = &mut cx.global_mut::<Session>().memory;
            mem.available_memory_probe = Some(available.clone());
            mem.on_memory_recovered = Some(recovered_calls.clone());
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 8]);
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().cloned().unwrap());
        assert!(cx.read(viewport::speculative_admission_allowed));
        assert!(
            cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_none()),
            "normal idle operation must not arm a recovery timer"
        );
        assert!(
            cx.read(|cx| viewer.read(cx).ahead_count_for_test()) > 0,
            "initial healthy view should plan read-ahead tiles"
        );

        // Low-memory pressure suppresses speculative read-ahead and arms ONE
        // bounded recovery check.
        available.set(Some(256 * MIB));
        let _ = cx.update(notify_low_memory);
        assert!(!cx.read(viewport::speculative_admission_allowed));
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_some()));
        assert_eq!(cx.read(|cx| viewer.read(cx).ahead_count_for_test()), 0);

        // While RAM stays low, bounded recovery check keeps speculation suppressed.
        cx.executor()
            .advance_clock(SPECULATIVE_RECOVERY_CHECK_INTERVAL);
        cx.run_until_parked();
        assert!(!cx.read(viewport::speculative_admission_allowed));
        assert_eq!(recovered_calls.get(), 0);

        // Memory recovers while the reader stays in the exact same single tab:
        // first healthy sample records recovery start, then one 30 s confirmation
        // restores read-ahead, stops the timer, and reconsiders queued jobs once.
        available.set(Some(8 * GIB));
        cx.executor()
            .advance_clock(SPECULATIVE_RECOVERY_CHECK_INTERVAL * 2);
        cx.run_until_parked();
        assert!(
            !cx.read(viewport::speculative_admission_allowed),
            "first healthy sample must still wait for the 30s confirmation window"
        );
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_some()));

        cx.executor()
            .advance_clock(crate::ledger::SPECULATIVE_RECOVERY_WINDOW);
        cx.run_until_parked();
        assert!(
            cx.read(viewport::speculative_admission_allowed),
            "speculative read-ahead must recover while staying in one tab"
        );
        assert!(
            cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_none()),
            "recovery timer must stop immediately once recovered"
        );
        assert_eq!(
            recovered_calls.get(),
            1,
            "speculative recovery must complete once on sustained confirmation"
        );
        draw_window(handle.window(), cx);
        cx.run_until_parked();
        assert!(
            cx.read(|cx| viewer.read(cx).ahead_count_for_test()) > 0,
            "active single tab must resume planning read-ahead tiles after recovery"
        );
    }

    #[gpui::test]
    fn failed_memory_query_at_recovery_deadline_backs_off_without_spinning(
        cx: &mut gpui::TestAppContext,
    ) {
        const GIB: u64 = 1 << 30;
        let available = std::rc::Rc::new(std::cell::Cell::new(Some(8 * GIB)));
        let probe_calls = std::rc::Rc::new(std::cell::Cell::new(0usize));

        cx.update(|cx| {
            let _ = test_session(cx);
            viewport::install_memory_pool_for_test(
                crate::ledger::Pool::for_mode_with_available(
                    crate::shell::settings::PerformanceMode::Auto,
                    Some(16 * GIB),
                    Some(8 * GIB),
                    None,
                ),
                cx,
            );
            let mem = &mut cx.global_mut::<Session>().memory;
            mem.available_memory_probe = Some(available.clone());
            mem.available_memory_probe_calls = Some(probe_calls.clone());
        });

        // 1. Low memory suppresses speculative read-ahead and arms 15 s check.
        available.set(Some(256 * MIB));
        let _ = cx.update(notify_low_memory);
        assert!(!cx.read(viewport::speculative_admission_allowed));
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_some()));

        // 2. First healthy sample starts the 30 s confirmation window.
        available.set(Some(8 * GIB));
        cx.executor()
            .advance_clock(SPECULATIVE_RECOVERY_CHECK_INTERVAL);
        cx.run_until_parked();
        assert!(!cx.read(viewport::speculative_admission_allowed));
        let calls_after_first_healthy = probe_calls.get();

        // 3. OS query fails (`None`) right at the 30 s confirmation deadline
        //    and stays `None` for 3 minutes: must back off (15s/30s/60s), never
        //    spin at 1 ms (~1,000 probes/sec).
        available.set(None);
        cx.executor()
            .advance_clock(crate::ledger::SPECULATIVE_RECOVERY_WINDOW);
        cx.run_until_parked();
        assert!(!cx.read(viewport::speculative_admission_allowed));

        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_secs(60));
            cx.run_until_parked();
            assert!(!cx.read(viewport::speculative_admission_allowed));
        }
        let probes_during_none = probe_calls.get() - calls_after_first_healthy;
        assert!(
            probes_during_none <= 8,
            "failed memory queries must use bounded 15-60 s backoff, got {probes_during_none} probes"
        );

        // 4. Two healthy readings separated by the 30 s confirmation window
        //    recover speculative read-ahead and stop the timer.
        available.set(Some(8 * GIB));
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert!(
            !cx.read(viewport::speculative_admission_allowed),
            "first healthy reading after None must restart the 30 s confirmation window"
        );

        cx.executor()
            .advance_clock(crate::ledger::SPECULATIVE_RECOVERY_WINDOW);
        cx.run_until_parked();
        assert!(
            cx.read(viewport::speculative_admission_allowed),
            "second healthy reading after 30 s must restore speculative read-ahead"
        );
        assert!(
            cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_none()),
            "recovery timer must stop once recovered"
        );
    }
}
