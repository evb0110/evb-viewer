# GPUI Windows backports

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_windows 0.3.0](https://crates.io/crates/gpui_platform_windows/0.3.0)
(archive SHA-256 `95287a8a84146797f782a341fabb59650cb433cb24c5b02711406c3a5b30b700`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.
Its `picker` gives `prompt_for_paths` a title and the file types to list.

`src/events.rs` carries five patches.

**Window placement.** Ignore `WM_MOVE` for a minimized window before its
deferred visibility notification can reach bounds observers.

**Tablet input.** Dispatch pen contact and hover from `WM_POINTER*` with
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
`wheel_tests` covers it.

**Contrast themes.** `WM_SYSCOLORCHANGE` and a changed `SPI_SETHIGHCONTRAST` call the window's
appearance observers. Upstream calls them only when the system goes from light to dark or back.

**Grab cursors.** `src/util.rs` shows the hand for `OpenHand` and `ClosedHand`, which fell back to
the arrow. Windows has no stock grab cursor.

**No crash from the frame thread.** `src/vsync.rs` took the compositor's refresh rate in hertz for
ticks per second and divided by zero when the refresh period was implausibly short.
`refresh_interval_survives_odd_compositor_answers` covers it. In `src/platform.rs` a graphics
device that five quick retries cannot recreate, as during a driver update, is tried again every
second instead of ending the app.

**Single session-end owner.** `src/platform.rs` exposes `defer_end_session()` so the viewer's own
`WM_ENDSESSION` window owns confirmed session end instead of GPUI's helper window exiting the
process before drafts and checkpoints finish flushing. `deferred_end_session_skips_gpui_quit_and_exit`
covers it.

The test modules import Rust's built-in `test` attribute explicitly to
avoid recursively expanding `gpui::test` from the wildcard import.
Run the vendored tests on Windows from `desktop/` with
`cargo test --locked -p gpui_platform_windows --lib -- hit_test_tests pen_tests wheel_tests vsync`.
Remove each patch, and the local notice entry with the last one, when the
pinned release contains it.
