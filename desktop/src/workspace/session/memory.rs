//! Single owner of low-memory release and recovery transitions across windows.
mod pressure;

use super::{Session, workspaces};
use crate::{
    viewport::{self, ReleaseScope},
    workspace::window::WorkspaceHandle,
};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Entity};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

const MIB: u64 = 1 << 20;
pub(crate) const LOW_MEMORY_COOLDOWN: Duration = Duration::from_secs(5);
pub(crate) const LOW_MEMORY_MAX_COOLDOWN: Duration = Duration::from_secs(120);
pub(crate) const LOW_MEMORY_RECOVERY_RESET: Duration = Duration::from_secs(180);
const LOW_MEMORY_RECOVERY_HYSTERESIS: u64 = 128 * MIB;
pub(crate) const SPECULATIVE_RECOVERY_CHECK_INTERVAL: Duration = Duration::from_secs(15);
const SPECULATIVE_RECOVERY_MAX_CHECK_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct MemoryReleaser {
    pending_deferred: Option<gpui::Task<()>>,
    pending_recovery: Option<gpui::Task<()>>,
    recovery_checks: u32,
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

impl MemoryReleaser {
    fn clear_recovery(&mut self) {
        self.pending_recovery = None;
        self.recovery_checks = 0;
    }
}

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
            cx.global_mut::<Session>().memory.pending_deferred = Some(cx.spawn(async move |cx| {
                cx.background_executor().timer(wait).await;
                cx.update(|cx| {
                    let _ = run_deferred_low_memory(cx);
                });
            }));
        }
        return 0;
    }
    let mem = &mut cx.global_mut::<Session>().memory;
    mem.pending_deferred = None;
    if last.is_some_and(|prev| now.saturating_duration_since(prev) >= LOW_MEMORY_RECOVERY_RESET) {
        mem.consecutive_low_memory = 0;
    }
    mem.last_low_memory = Some(now);
    mem.consecutive_low_memory = mem.consecutive_low_memory.saturating_add(1);
    release_windows(cx, false)
}

fn live_available_memory(_cx: &App) -> Option<u64> {
    #[cfg(test)]
    if let Some(mem) = _cx.try_global::<Session>().map(|s| &s.memory)
        && let Some(probe) = mem.available_memory_probe.as_ref()
    {
        if let Some(calls) = mem.available_memory_probe_calls.as_ref() {
            calls.set(calls.get().saturating_add(1));
        }
        return probe.get();
    }
    crate::ledger::host_available_memory()
}

fn finish_speculative_recovery(cx: &mut App) {
    if cx.has_global::<Session>() {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.clear_recovery();
        mem.consecutive_low_memory = 0;
        #[cfg(test)]
        if let Some(counter) = mem.on_memory_recovered.as_ref() {
            counter.set(counter.get().saturating_add(1));
        }
    }
    if let Some(supervisor) = crate::jobs::existing_app() {
        supervisor.reconsider_queued();
    }
    for handle in workspaces(cx) {
        let Ok(ws) = handle.read(cx) else { continue };
        let viewers: Vec<Entity<viewport::Viewer>> = ws
            .agent_tabs()
            .1
            .into_iter()
            .filter(|(_, _, shown, _)| *shown)
            .map(|(_, _, _, v)| v.clone())
            .collect();
        for viewer in viewers {
            viewer.update(cx, |v, cx| v.resume_speculative_read_ahead(cx));
        }
    }
}

fn schedule_speculative_recovery(cx: &mut App, replace_existing: bool) {
    let Some(pool) = viewport::memory_pool(cx) else {
        return;
    };
    if !cx.has_global::<Session>() {
        return;
    }
    if !pool.is_speculative_suppressed() {
        cx.global_mut::<Session>().memory.clear_recovery();
        return;
    }
    if !replace_existing && cx.global::<Session>().memory.pending_recovery.is_some() {
        return;
    }
    let checks = cx.global::<Session>().memory.recovery_checks;
    let remaining = pool.speculative_recovery_remaining(cx.background_executor().now());
    let delay = remaining.filter(|d| !d.is_zero()).unwrap_or_else(|| {
        SPECULATIVE_RECOVERY_CHECK_INTERVAL
            .saturating_mul(1u32.checked_shl(checks.min(2)).unwrap_or(4))
            .min(SPECULATIVE_RECOVERY_MAX_CHECK_INTERVAL)
    });
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            if cx.has_global::<Session>() {
                cx.global_mut::<Session>().memory.pending_recovery = None;
                let _ = refresh_memory_budget_inner(cx, true);
            }
        });
    });
    let mem = &mut cx.global_mut::<Session>().memory;
    mem.pending_recovery = Some(task);
    if remaining.is_none_or(|d| d.is_zero()) {
        mem.recovery_checks = mem.recovery_checks.saturating_add(1);
    }
}

/// Single owner of refreshing the raster pool and observing `suppressed -> recovered`.
fn refresh_memory_budget_inner(cx: &mut App, replace_timer: bool) -> Option<u64> {
    let available = live_available_memory(cx);
    let Some(pool) = viewport::memory_pool(cx) else {
        return available;
    };
    let was_suppressed = pool.is_speculative_suppressed();
    let _ = pool.update_available_at(available, cx.background_executor().now());
    match (was_suppressed, pool.is_speculative_suppressed()) {
        (true, false) => finish_speculative_recovery(cx),
        (_, true) => schedule_speculative_recovery(cx, replace_timer),
        (false, false) if cx.has_global::<Session>() => {
            cx.global_mut::<Session>().memory.clear_recovery();
        }
        (false, false) => {}
    }
    available
}

fn run_deferred_low_memory(cx: &mut App) -> u64 {
    if !cx.has_global::<Session>() {
        return 0;
    }
    cx.global_mut::<Session>().memory.pending_deferred = None;
    #[cfg(test)]
    if let Some(probe) = cx.global::<Session>().memory.pressure_probe.clone() {
        return if probe.get() {
            notify_low_memory(cx)
        } else {
            0
        };
    }
    maybe_release_on_low_available(cx)
}

fn release_windows(cx: &mut App, manual: bool) -> u64 {
    crate::application::ahead::clear(cx);
    let _ = refresh_memory_budget_inner(cx, false);
    if !manual {
        if let Some(pool) = viewport::memory_pool(cx) {
            let _ = pool.note_low_memory_pressure();
        }
        schedule_speculative_recovery(cx, false);
    }
    let handles = if manual && !cx.has_global::<Session>() {
        cx.windows()
            .into_iter()
            .filter_map(WorkspaceHandle::of)
            .collect()
    } else {
        workspaces(cx)
    };
    let (mut freed, mut released) = (0u64, HashSet::new());
    for handle in handles {
        let _ = handle.update(cx, |ws, window, cx| {
            let tabs: Vec<_> = ws
                .agent_tabs()
                .1
                .into_iter()
                .map(|(_, _, s, v)| (s, v.clone()))
                .collect();
            for (shown, viewer) in tabs {
                let (bytes, retired) = viewer.update(cx, |v, cx| {
                    let out = if manual {
                        (v.free_rebuildable_caches(cx), Vec::new())
                    } else {
                        let scope = if shown {
                            ReleaseScope::KeepVisiblePage
                        } else {
                            ReleaseScope::DropAll
                        };
                        v.release_for_memory(scope)
                    };
                    if v.reader_key().is_some_and(|k| released.insert(k)) {
                        let _ = v.request_engine_release(manual);
                    }
                    out
                });
                freed = freed.saturating_add(bytes);
                for image in retired {
                    let _ = window.drop_image(image);
                }
            }
        });
    }
    freed
}

pub(crate) fn release_memory_manual(cx: &mut App) -> u64 {
    release_windows(cx, true)
}

pub(crate) fn maybe_release_on_low_available(cx: &mut App) -> u64 {
    if !cx.has_global::<Session>() {
        return 0;
    }
    let available = refresh_memory_budget_inner(cx, false);
    let total = crate::ledger::host_memory();
    if is_memory_low(available, total) {
        notify_low_memory(cx)
    } else {
        if available.is_some_and(|a| {
            a >= low_memory_threshold(total).saturating_add(LOW_MEMORY_RECOVERY_HYSTERESIS)
        }) {
            cx.global_mut::<Session>().memory.consecutive_low_memory = 0;
        }
        0
    }
}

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
    let (tx, mut rx) = mpsc::channel::<()>(2);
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

pub(crate) fn stop_memory_pressure_watcher(cx: &mut App) {
    if cx.has_global::<Session>() {
        let mem = &mut cx.global_mut::<Session>().memory;
        mem.pending_deferred = None;
        mem.clear_recovery();
        mem._pressure = None;
    }
}

fn low_memory_threshold(total: Option<u64>) -> u64 {
    total.map_or(256 * MIB, |total| (total / 10).clamp(256 * MIB, 512 * MIB))
}

pub(crate) fn is_memory_low(available: Option<u64>, total: Option<u64>) -> bool {
    available.is_some_and(|avail| avail <= low_memory_threshold(total))
}

pub(crate) fn low_memory_cooldown(consecutive: u32) -> Duration {
    match consecutive {
        0 => Duration::ZERO,
        1 => LOW_MEMORY_COOLDOWN,
        2 => Duration::from_secs(15),
        3 => Duration::from_secs(45),
        _ => LOW_MEMORY_MAX_COOLDOWN,
    }
}

pub(crate) fn remaining_low_memory_cooldown(
    last: Option<Instant>,
    consecutive: u32,
    now: Instant,
) -> Option<Duration> {
    let elapsed = now.saturating_duration_since(last?);
    (elapsed < LOW_MEMORY_RECOVERY_RESET)
        .then(|| low_memory_cooldown(consecutive).checked_sub(elapsed))
        .flatten()
        .filter(|wait| !wait.is_zero())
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
        assert!(remaining_low_memory_cooldown(None, 1, now).is_none());
        assert!(
            remaining_low_memory_cooldown(Some(now - Duration::from_secs(1)), 1, now).is_some()
        );
        assert!(
            remaining_low_memory_cooldown(
                Some(now - LOW_MEMORY_COOLDOWN - Duration::from_millis(1)),
                1,
                now
            )
            .is_none()
        );

        // Exponential backoff under lasting pressure prevents 5-second thrashing.
        assert_eq!(low_memory_cooldown(0), Duration::ZERO);
        assert_eq!(low_memory_cooldown(1), LOW_MEMORY_COOLDOWN);
        assert_eq!(low_memory_cooldown(2), Duration::from_secs(15));
        assert_eq!(low_memory_cooldown(3), Duration::from_secs(45));
        assert_eq!(low_memory_cooldown(4), LOW_MEMORY_MAX_COOLDOWN);
        assert_eq!(low_memory_cooldown(10), LOW_MEMORY_MAX_COOLDOWN);
        assert!(
            remaining_low_memory_cooldown(Some(now - Duration::from_secs(10)), 2, now).is_some()
        );
        assert!(
            remaining_low_memory_cooldown(Some(now - Duration::from_secs(16)), 2, now).is_none()
        );
        assert!(
            remaining_low_memory_cooldown(Some(now - LOW_MEMORY_RECOVERY_RESET), 10, now).is_none()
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
    fn pressure_watcher_stops_cleanly_on_quit(cx: &mut gpui::TestAppContext) {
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

        assert!(cx.read(|cx| cx.global::<Session>().memory.quit_registered));
        assert!(cx.read(|cx| cx.global::<Session>().memory._pressure.is_some()));

        // Arm both deferred recheck and speculative recovery timers, then stop on quit.
        let _ = cx.update(notify_low_memory);
        let _ = cx.update(notify_low_memory);
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_some()));

        cx.update(stop_memory_pressure_watcher);
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_deferred.is_none()));
        assert!(cx.read(|cx| cx.global::<Session>().memory.pending_recovery.is_none()));
        assert!(cx.read(|cx| cx.global::<Session>().memory._pressure.is_none()));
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
        let (wake_tx, _wake_rx) = std::sync::mpsc::sync_channel(64);
        cx.update(|cx| {
            let options = test_session(cx);
            cx.global_mut::<Session>().memory.pressure_probe = Some(pressure.clone());
            let opened = cx.global::<Session>().readers.unanswered_pdf_pages(
                path.clone(),
                vec![page; 10],
                wake_tx,
            );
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
        assert_eq!(
            cx.read(|cx| viewer.read(cx).ledger_used_for_test()),
            used_with_new_tiles,
            "recovered pressure must skip deferred release"
        );

        // Case B: pressure persists during cooldown AND new off-screen tiles accumulate
        // -> deferred check runs after cooldown and frees them while keeping visible page intact.
        pressure.set(true);
        assert!(cx.update(notify_low_memory) > 0);
        let used_clean = cx.read(|cx| viewer.read(cx).ledger_used_for_test());
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(cx.update(notify_low_memory), 0);
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.seed_memory_test_tiles_for_test(&[9, 10], 64 * 1024, cx);
            });
        });
        let used_before_deferred = cx.read(|cx| viewer.read(cx).ledger_used_for_test());
        assert!(used_before_deferred > used_clean);
        cx.executor().advance_clock(Duration::from_secs(15));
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
    fn short_memory_dip_on_strong_host_keeps_inactive_tabs_warm(cx: &mut gpui::TestAppContext) {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let paths: Vec<_> = (1..=3)
            .map(|i| {
                let path = dir.path().join(format!("warm-{i}.pdf"));
                std::fs::write(&path, format!("%PDF-1.4\n%{i}\n")).unwrap();
                path
            })
            .collect();
        let available = std::rc::Rc::new(std::cell::Cell::new(Some(8 * GIB)));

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
            cx.global_mut::<Session>().memory.available_memory_probe = Some(available.clone());
            let seeds: Vec<Seed> = paths
                .iter()
                .map(|path| {
                    let opened = cx
                        .global::<Session>()
                        .readers
                        .inert_pdf_pages(path.clone(), vec![page; 4]);
                    Seed::opened(Ok(opened))
                })
                .collect();
            window::open(options, seeds, None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        // Short memory dip to 256 MiB on a 16 GiB host: static pool_tier stays Large,
        // so switching tabs reconciles lifecycle WITHOUT evicting clean inactive tabs to Cold.
        available.set(Some(256 * MIB));
        let _ = cx.update(maybe_release_on_low_available);
        assert_eq!(cx.read(viewport::pool_tier), crate::ledger::Tier::Large);
        let _ = cx.update(|cx| {
            handle.update(cx, |ws, window, cx| {
                let tabs: Vec<String> = ws
                    .agent_tabs()
                    .1
                    .into_iter()
                    .map(|(id, _, _, _)| id.to_owned())
                    .collect();
                ws.select_pane(&tabs[0], window, cx);
            })
        });
        cx.run_until_parked();
        let all_warm = cx.read(|cx| {
            handle
                .read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .all(|(_, _, _, viewer)| !viewer.read(cx).is_cold_for_test())
        });
        assert!(
            all_warm,
            "short memory dip on a strong host must not close inactive documents to Cold"
        );
    }

    #[gpui::test]
    fn pressure_between_target_change_and_first_plan_preserves_held_picture_and_scan_original(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let path = dir.path().join("hold-race.pdf");
        std::fs::write(&path, b"%PDF-1.4\n%hold\n").unwrap();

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
            });
        });
        draw_window(handle.window(), cx);
        cx.run_until_parked();

        // Target changes (page turn hold captured), BEFORE first new plan runs:
        // doc.tiles.viewport_ready() is still true for the old plan!
        cx.update(|cx| {
            viewer.update(cx, |v, _| v.trigger_page_turn_hold_for_test(2));
        });
        assert!(cx.read(|cx| viewer.read(cx).has_page_turn_hold_for_test()));
        assert!(cx.read(|cx| viewer.read(cx).has_last_complete_frame_for_test()));

        // Low-memory pressure arrives RIGHT BETWEEN target change and first new plan.
        let _ = cx.update(notify_low_memory);
        assert!(
            cx.read(|cx| viewer.read(cx).has_page_turn_hold_for_test()),
            "page_turn_hold must survive pressure before the first new plan"
        );
        assert!(
            cx.read(|cx| viewer.read(cx).has_last_complete_frame_for_test()),
            "last_complete_frame must survive pressure before the first new plan"
        );

        // Joined #3931 Scan Cleanup check: hold sharp Original while Cleaned waits,
        // emit low memory, minimize/restore window -> exact same Original survives.
        let original = cx
            .update(|cx| viewer.update(cx, |v, cx| v.open_scan_with_loading_original_for_test(cx)));
        assert!(cx.read(|cx| {
            viewer
                .read(cx)
                .holds_scan_loading_original_for_test(&original)
        }));

        cx.executor().advance_clock(LOW_MEMORY_RECOVERY_RESET);
        let _ = cx.update(notify_low_memory);
        assert!(
            cx.read(|cx| viewer
                .read(cx)
                .holds_scan_loading_original_for_test(&original)),
            "Scan Cleanup loading_original must survive low-memory pressure"
        );

        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Hidden);
        cx.executor().advance_clock(Duration::from_secs(4));
        cx.run_until_parked();
        cx.simulate_window_visibility_change(handle.window(), WindowVisibility::Visible);
        draw_window(handle.window(), cx);
        cx.run_until_parked();
        assert!(
            cx.read(|cx| viewer
                .read(cx)
                .holds_scan_loading_original_for_test(&original)),
            "same sharp Scan Cleanup loading_original must survive minimize/restore"
        );
    }

    #[gpui::test]
    fn refresh_right_before_recovery_timer_still_wakes_other_stationary_window(
        cx: &mut gpui::TestAppContext,
    ) {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let page = letter_page();
        let p1 = dir.path().join("win1.pdf");
        let p2 = dir.path().join("win2.pdf");
        std::fs::write(&p1, b"%PDF-1.4\n%1\n").unwrap();
        std::fs::write(&p2, b"%PDF-1.4\n%2\n").unwrap();
        let available = std::rc::Rc::new(std::cell::Cell::new(Some(8 * GIB)));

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
            cx.global_mut::<Session>().memory.available_memory_probe = Some(available.clone());
            let o1 = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(p1.clone(), vec![page; 6]);
            let o2 = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(p2.clone(), vec![page; 6]);
            window::open(options.clone(), vec![Seed::opened(Ok(o1))], None, cx);
            window::open(options, vec![Seed::opened(Ok(o2))], None, cx);
        });
        cx.run_until_parked();
        let handles = cx.read(workspaces);
        assert_eq!(handles.len(), 2);
        for handle in &handles {
            draw_window(handle.window(), cx);
        }
        cx.run_until_parked();
        let stationary_viewer = cx.read(|cx| {
            handles[1]
                .read(cx)
                .unwrap()
                .active_viewer()
                .cloned()
                .unwrap()
        });

        // Suppress speculation across both windows.
        available.set(Some(256 * MIB));
        let _ = cx.update(notify_low_memory);
        assert_eq!(
            cx.read(|cx| stationary_viewer.read(cx).ahead_count_for_test()),
            0
        );

        // Start recovery window.
        available.set(Some(8 * GIB));
        cx.executor()
            .advance_clock(SPECULATIVE_RECOVERY_CHECK_INTERVAL);
        cx.run_until_parked();
        assert!(!cx.read(viewport::speculative_admission_allowed));

        // Advance right up to the confirmation deadline and trigger a refresh
        // from window 1's lifecycle path BEFORE the timer fires.
        cx.executor()
            .advance_clock(crate::ledger::SPECULATIVE_RECOVERY_WINDOW);
        let _ = cx.update(maybe_release_on_low_available);
        cx.run_until_parked();
        assert!(cx.read(viewport::speculative_admission_allowed));
        draw_window(handles[1].window(), cx);
        cx.run_until_parked();
        assert!(
            cx.read(|cx| stationary_viewer.read(cx).ahead_count_for_test()) > 0,
            "stationary window 2 must be woken and resume read-ahead whichever caller refreshed first"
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
