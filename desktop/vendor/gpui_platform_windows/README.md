# GPUI Windows backports

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_windows 0.3.0](https://crates.io/crates/gpui_platform_windows/0.3.0)
(archive SHA-256 `95287a8a84146797f782a341fabb59650cb433cb24c5b02711406c3a5b30b700`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.
Its `picker` gives `prompt_for_paths` a title and the file types to list.

**Window placement.** `src/events.rs` ignores `WM_MOVE` for a minimized window before its
deferred visibility notification can reach bounds observers.

**Tablet input.** `src/events.rs` dispatches pen contact and hover from `WM_POINTER*` with
the current tool, barrel button and coalesced positions in logical client
coordinates. Windows still promotes touch to mouse events, which carry
their source through `GetCurrentInputMessageSource`. The viewer uses that
source to ignore a palm during a stroke.

**Caption button hit-testing.** Backports
[GPUI #4598](https://github.com/zed-industries/zed/issues/4598) in
`handle_hit_test_msg`: when a hidden-titlebar window handles `WM_NCHITTEST`,
return `HTCLOSE`, `HTMAXBUTTON` and `HTMINBUTTON` before checking the manual
top resize band (`HTTOP` / `HTTOPRIGHT`) so the top edge of drawn caption
buttons stays clickable and Windows 11 snap layouts trigger on `HTMAXBUTTON`,
while free title-row drag space (`HTCAPTION`) still yields to the top resize
band. `hit_test_tests` covers both caption buttons and top-edge resize bands.

**One screen per wheel notch.** With that system setting the line or character count is the
`WHEEL_PAGESCROLL` sentinel (`u32::MAX`), which jumped to the end of the document. A notch now
scrolls the window's height or width; Control-wheel keeps three lines so that zoom is unchanged.
It arrives in pixels, as a touchpad's packets do, so `evb_pointer::SCREEN_NOTCHES` tells the app the
notches while it hears the message.
`wheel_tests` covers it.

**Contrast themes.** In `src/events.rs`, `WM_SYSCOLORCHANGE` and a changed `SPI_SETHIGHCONTRAST` call the window's
appearance observers. Upstream calls them only when the system goes from light to dark or back.

**Clipboard.** `src/clipboard.rs` tries ten times within 50 ms to open a clipboard that another
program holds. `src/clipboard_data.rs` finds the pixels of a picture whose header holds its own
colour masks, 12 bytes earlier than before, and refuses a header that points past the data. The
viewer's own tests include that file. The `metadata` of a `ClipboardString` is given to every
program as "HTML Format", in place of GPUI's two private formats, which are no longer read back.
Never put private data in it.

**Show in Explorer.** `src/platform.rs` opens the folder when Explorer answers "file not found" for
a file that exists. GPUI compared that answer with the wrong number.

**Coasting touchpad.** `src/direct_manipulation.rs` reports a scroll in Direct Manipulation's inertia as
`ScrollSource::Touch`, as the vendored macOS backend does for momentum. GPUI sent it as if the fingers
were still down.

**Smallest window.** `handle_get_min_max_info_msg` in `src/events.rs` limits the smallest size to the
work area of the window's monitor. On a small screen with a high scale it was larger than the screen, so
the lower part of the window was out of reach.

**Grab cursors.** `src/util.rs` shows the hand for `OpenHand` and `ClosedHand`, which fell back to
the arrow. Windows has no stock grab cursor.

**No crash from the frame thread.** `src/vsync.rs` took the compositor's refresh rate in hertz for
ticks per second and divided by zero when the refresh period was implausibly short.
`refresh_interval_survives_odd_compositor_answers` covers it. In `src/platform.rs` a graphics
device that five quick retries cannot recreate, as during a driver update, is tried again every
second instead of ending the app. `src/events.rs` does the same for a window that cannot be rebuilt
on the new device.

**Single session-end owner.** `src/platform.rs` exposes `defer_end_session()` so the viewer's own
`WM_ENDSESSION` window owns confirmed session end instead of GPUI's helper window exiting the
process before drafts and checkpoints finish flushing. `deferred_end_session_skips_gpui_quit_and_exit`
covers it.

**Upstream fixes made after 0.3.0.** Each is the upstream change, fitted to this copy:

- [#358](https://github.com/zed-industries/gpui/pull/358): the frame thread leaves windows that cannot be
  seen alone. `a_minimized_window_is_not_painted` covers it.
- [#326](https://github.com/zed-industries/gpui/pull/326): `MouseExited` when the pointer leaves the
  window, so hover ends. `a_pointer_that_leaves_the_window_is_reported` covers it.
- [#549](https://github.com/zed-industries/gpui/pull/549): an unused Alt+letter no longer beeps or looks
  for a menu. `unused_alt_letters_never_reach_the_system_menu` covers it.
- [#290](https://github.com/zed-industries/gpui/pull/290): sleep, wake, power mode and display callbacks
  run from the message loop, not inside whatever the app was doing.
  `test_broadcasts_run_callbacks_from_message_loop` covers it.
- [#988](https://github.com/zed-industries/gpui/pull/988): an input method's error code is no longer taken
  for a buffer size, which ended the app. `ime_tests` covers it.
- [#607](https://github.com/zed-industries/gpui/pull/607): each move asks which monitor the window is on.
  It needs two monitors, so no test covers it.

**Size after minimizing.** `handle_size_msg` in `src/events.rs` did not resize the drawing surface of a
window that came back at another size, as with Maximize in the taskbar menu.
`a_window_minimized_at_one_size_and_shown_at_another_draws_at_the_new_one` covers it. Not fixed upstream.

**Save As in a network folder.** `src/platform.rs` gave the shell a `\\?\UNC\` folder it cannot parse and
then showed no dialog at all. It now keeps the plain spelling, and a folder that cannot be found only loses
the start folder. `the_save_dialog_can_start_in_a_network_folder` covers it. Not fixed upstream.

**Ending in the Save dialog.** `src/platform.rs` sets the ending of the suggested name as the default one, so
a name typed without an ending gets it. The viewer refused such a name.

**Demand-driven vsync (EVB Viewer).** `src/vsync_wake.rs`, `src/platform.rs`, `src/window.rs`,
`src/events.rs`, and `src/direct_manipulation.rs` park the `VSyncProvider` thread when every window
is idle instead of waking at every screen refresh. `PlatformWindow::frame_waker` and
`schedule_frame`, resizes, Direct Manipulation touchpad gestures/inertia, deferred re-entrant
draws (both via `DrawCoordinator` and via a definite deferral check when GPUI's `draw_in_progress`
returns before `Platform::thermal_state`, without retrying clean frames), display/resume
broadcasts, and device-lost recovery re-arm the per-window request flag and wake the thread.
Outstanding demand is preserved while a window is cloaked by DWM (for example, on an inactive
virtual desktop), woke on uncloak via `EVENT_OBJECT_UNCLOAKED` with a targeted cloaked-demand
recheck fallback, and invalidated on the first presentable transition. `draw_window` validates the
current paint region before running frame work and the IME tail so a follow-up `RedrawWindow`
arriving before the tail finishes is not cleared. `vsync_wake` (also included in the viewer's
cross-platform tests), `an_idle_window_stops_painting_after_its_first_frame`,
`resize_animation_and_stepped_blink_wake_the_frame_thread`,
`cloaked_dirty_window_paints_on_uncloak_when_parked_and_with_active_peer`,
`paint_pumped_during_synchronous_draw_gets_followup_and_clean_frame_does_not_spin`, and
`invalidation_arriving_before_ime_tail_delivers_final_animation_frame` cover it.

The test modules import Rust's built-in `test` attribute explicitly to
avoid recursively expanding `gpui::test` from the wildcard import.
Run the vendored tests on Windows from `desktop/` with
`cargo test --locked -p evb-desktop -p gpui_platform_windows --lib -- hit_test_tests pen_tests wheel_tests
ime_tests window_tests vsync vsync_wake test_broadcasts the_save_dialog --test-threads=1`. The window tests need a desktop.
Remove each patch, and the local notice entry with the last one, when the
pinned release contains it.
