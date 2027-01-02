# GPUI Linux patches

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_linux 0.3.0](https://crates.io/crates/gpui_platform_linux/0.3.0)
(SHA-256 `661f1ddbc3dd778f083f4bdffc931dfc13ad02c6d4c1b6b434c4b85dbcf12f51`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.
Its `picker` gives `prompt_for_paths` a title and the file types to list.

`src/linux/x11/client.rs` and `src/linux/x11/window.rs` backport
[GPUI #848](https://github.com/zed-industries/gpui/pull/848) at
[`6799e114`](https://github.com/zed-industries/gpui/commit/6799e114edf963c2df89bc534af7f92ad6e17c5b),
including its visual selection test in a new test module for 0.3.0.
On X11 without a compositing manager, prefer an opaque visual so Mesa
23.2 lavapipe can present the window. Keep the transparent visual when the
screen has a compositing manager.

**Software drawing under a compositor (EVB Viewer).** `src/linux/x11/window.rs`
takes the opaque visual under a compositing manager too when the chosen adapter
is Mesa's software renderer before 24.0: it presents nothing into an ARGB
window, so the whole window showed the desktop behind it
([GPUI #192](https://github.com/zed-industries/gpui/issues/192)). Seen with
23.2.1; 24.0.5, 25.2.8 and 26.0.8 draw and keep the transparent visual, and an
unknown version counts as old. Such a window gets the window manager's own
frame, as without a compositor. The adapter is known once the first window has
a renderer; if that window took the wrong visual, it is made again before it is
shown.

**XI2 tablet input (EVB Viewer, ED-05).** `src/linux/x11/client.rs` retains
non-scrolling tablet devices. The XI2 source id distinguishes stylus, eraser
and direct touch from mouse and touchpad input. Each motion reaches GPUI
separately. Run `cargo test --locked -p evb-desktop -p gpui_platform_linux --lib -- tablet_devices`
from `desktop/` on Linux.

**Native Wayland tablets (EVB Viewer, ED-05).** `src/linux/wayland/client.rs`
binds tablet-v2 when available. `client/tablet.rs` dispatches each tool's
surface-local frames through the same GPUI callbacks and pointer scope as
XI2. The ordinary pointer keeps its own focus and buttons. Run the command
above with the filter `wayland::client::tablet`.

**X11 HiDPI `WM_SIZE_HINTS` minimum size (EVB Viewer, C2/C10).**
`src/linux/x11/window.rs` converts `params.window_min_size` from logical
pixels to device pixels via `to_device_pixels(scale_factor)` before writing
`WM_SIZE_HINTS.min_size`, matching `params.bounds` and preventing HiDPI X11
displays from shrinking windows below their logical minimum size.

**Smallest window (EVB Viewer).** The smallest size is never larger than the room on the window's
monitor, and follows the window to another one. `src/linux/x11/window.rs` asks RandR and the window
manager, `src/linux/wayland/window.rs` takes `configure_bounds` or the size of the output. Run the
command above with the filter `a_window_has_the_room`.

**Long file drops (EVB Viewer, A22.02).** `src/linux/x11/client.rs` reads the whole dropped file list,
not only its first 4 KiB, and refuses a list the source sends in pieces. It prefers `text/uri-list`
to a text type the source names first ([GPUI #533](https://github.com/zed-industries/gpui/pull/533)),
uses the source's own coordinates ([#947](https://github.com/zed-industries/gpui/pull/947)), and holds
a drop until the list it asked for arrives. `src/linux/wayland/client.rs` holds a drop the same way.
Run the command above with the filters `xdnd` and `drop`.

**Input before drawing (EVB Viewer).** Each refresh tick in `src/linux/x11/client.rs` handles the
waiting X events before it draws, and again after. The Vulkan driver's threads read from the same
connection and queue input without waking the loop, so a tick that drew first showed it one frame
late. Run the command above with the filter `a_tick_draws_the_input`.

**Pinch scale (EVB Viewer).** Both clients send each pinch update as the change relative to the
previous scale, not the difference of the two, so the app's product of `1 + delta` follows the
gesture and returns to its start. Run the command above with the filter `pinch_tests`.

**X11 text aliases (EVB Viewer).** `src/linux/x11/clipboard.rs` serves the two
`text/plain;charset=utf-8` targets it advertises from the stored `UTF8_STRING`. Run the command
above with the filter `served_format_tests`.

**Wayland text copied with its picture (EVB Viewer).** `src/linux/wayland/clipboard.rs` asks the
owner for one kind only, the one that `evb_pointer::clipboard::wanted` names, so a text field never
waits for a picture and a picture is found beside its text. Run the command above with the filter
`wayland::clipboard`.

**X11 clipboard owner that does not answer (EVB Viewer).** `src/linux/x11/clipboard.rs` gives up
after the first time-out (4 s) instead of asking for each of 15 formats in turn (up to a minute).

**X11 text copied with its picture (EVB Viewer).** `src/linux/x11/clipboard.rs` asks for one
kind only, by the rule given for Wayland above. Run
`xvfb-run -a cargo test --locked -p gpui_platform_linux -p evb-desktop --lib -- --ignored text_copied`
from `desktop/` on Linux.

**HTML beside the text (EVB Viewer).** GPUI has no HTML clipboard entry. The Linux, macOS and Windows
layers therefore give the `metadata` of a `ClipboardString` to every other program as the HTML form
of its text: `text/html` in `src/linux/x11/clipboard.rs` and `src/linux/wayland/clipboard.rs`.
Never put private data in it.

**X11 window state and empty preedit (EVB Viewer).** `src/linux/x11/window.rs` keeps a minimized
window maximized ([GPUI #532](https://github.com/zed-industries/gpui/pull/532)) and ignores an empty
preedit without a composition ([#944](https://github.com/zed-industries/gpui/pull/944)). Run the
command above with the filter `preedit`.

**Early Wayland title and app id (EVB Viewer).** `src/linux/wayland/window.rs` sets both before the
renderer exists ([GPUI #645](https://github.com/zed-industries/gpui/pull/645)).

**Portal that stops (EVB Viewer).** `src/linux/platform.rs` ends an open file dialog with an error
when the portal leaves the session bus.

**Wayland axis-only wheels (EVB Viewer).** Use the axis delta for wheel
frames without discrete or value120 steps. Run the command above with
the filter `wheel_axis_is_used_only_without_step_counts`.

**Lost graphics device (EVB Viewer).** `src/linux/graphics_fallback.rs` takes any adapter that
draws, software included, after five failed tries to get a graphics card back. GPUI asked for a
card forever and kept a dead window.

**Digits with Ctrl (EVB Viewer).** `src/linux/platform.rs` gives a Ctrl shortcut the digit of a
number-row key whose layout types digits with Shift, such as French AZERTY, so Ctrl+0, Ctrl+1 and
Ctrl+2 work there.

Remove each patch, and the local notice entry with the last one, when the
pinned release contains it.

**Large X11 clipboard (EVB Viewer).** `src/linux/x11/clipboard.rs` sends a
selection larger than one X request (about 16 MiB) incrementally (ICCCM INCR),
and a request it cannot answer no longer ends the serving thread. Run
`xvfb-run -a cargo test --locked -p gpui_platform_linux -p evb-desktop --lib -- --ignored large_selections`
from `desktop/` on Linux.

**X11 window placement (EVB Viewer).** `src/linux/x11/window.rs` asks for the
given position, starts maximized or fullscreen through `_NET_WM_STATE` before
the window appears, and reports the visible frame without the client-side
shadow. It announces the shadow only after the window has appeared, because a
window manager that reads the shadow earlier cuts it out of the window. A
stored frame therefore opens the same window again.

**`ashpd` 0.14 / `zbus` 6 (EVB Viewer).** `Cargo.toml` updates `ashpd` from
`0.13` to `0.14` (already in `desktop/Cargo.lock` via `gpui-base` and `oo7`),
removing the duplicate `ashpd 0.13` copy and moving portal and power-profile
D-Bus calls off unmaintained `zvariant` (`RUSTSEC-2026-0370..0372`).
`accesskit_unix` still pulls `zbus 5` and `zvariant` into `desktop/Cargo.lock`
until upstream `atspi` moves to `zbus 6`. `src/linux/platform.rs` updates
`InhibitFlags::SUSPEND` for `bitflags`, and `src/linux/power.rs` updates
`zbus` 6 builder and `Variant` calls. Run
`cargo test --locked -p gpui_platform_linux --lib power::tests` from `desktop/`
on Linux.
