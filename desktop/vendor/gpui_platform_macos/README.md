# GPUI macOS backports

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_macos 0.3.0](https://crates.io/crates/gpui_platform_macos/0.3.0)
(SHA-256 `c824aeadb7d718d6407c7cb61912844a89e948085419446b641af737657d3afd`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.
Its `picker` gives `prompt_for_paths` a title and the file types to list.

`src/platform.rs` and the export of its two termination functions in
`src/gpui_platform_macos.rs` carry the menu and shutdown patches.
`src/events.rs` preserves the scroll momentum phase.

**Menu actions.** The action tables and tests from
[GPUI #761](https://github.com/zed-industries/gpui/pull/761) for
[issue #760](https://github.com/zed-industries/gpui/issues/760), including the
[reserved AppKit tag range and unknown-tag handling](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/crates/gpui_platform_macos/src/platform.rs).
Validation uses the 0.3 boolean callback. Rebuilding one menu releases its old
actions while preserving the other menu's commands.

**Termination requests (EVB Viewer, W42).** GPUI 0.3.0 implements only
`applicationWillTerminate:`, so Dock-menu Quit, logout, restart and shutdown
ended the process without the app's quit flow. The delegate now implements
`applicationShouldTerminate:`. An app that calls `on_termination_request`
receives each termination GPUI did not start, and AppKit waits with
`NSTerminateLater`. GPUI's next quit replies YES instead of sending
`terminate:` again, and `cancel_termination` replies NO. GPUI's own quit, and
an app without the hook, still terminate at once. No upstream issue tracks
this yet; `termination_tests` covers the state and the registered delegate
method without a window.

**Scroll momentum.** GPUI 0.3 has one phase field and does not generate
touchscreen pans on macOS. AppKit scroll events use `ScrollSource::Touch`
for momentum and `Pointer` for direct contact. Each carries its own phase.
Next's `appkit_momentum_reaches_next_and_never_reclaims_a_jump` test injects
both phases through the converter. Remove this mapping when GPUI exposes
momentum directly.

**Tablet input (EVB Viewer, ED-05).** `src/window.rs` receives proximity
events and scopes the pointer sample to the normal GPUI callback.
`src/events.rs` remembers the tool by AppKit device ID until it leaves
proximity. A mouse click still carries no tablet information. Next's
`appkit_tablet_tool_follows_its_own_proximity` test covers a pen and an
eraser in range together and a tablet cursor.

**Save panel names (EVB Viewer).** GPUI 0.3.0 gives the panel no allowed type and then drops
the last extension of a name such as `a.sql.s` on macOS 15, which also turned a confirmed
`scan.pdf.pdf` into `scan.pdf` and replaced that file unasked
([zed #16969](https://github.com/zed-industries/zed/issues/16969)). The path is now returned
exactly as the panel confirmed it. The panel's allowed content type comes from the suggested
name's extension, so AppKit adds a missing extension before its own replace question. A
suggested name without an extension sets no type. `save_panel_tests` covers the type choice.

**Window placement (EVB Viewer).** Convert display-local top-left bounds to
an AppKit frame and apply it before showing the window. This preserves the
outer height with a system title bar and the vertical offset on other screens.
The inverse conversion is covered by `placement_round_trips_on_offset_screens`.

Run the vendored tests from `desktop/` with
`cargo test --locked -p evb-desktop -p gpui_platform_macos --lib -- termination_tests menu_action_tests save_panel_tests`.
Remove each patch, and the local notice entry with the last one, when the
pinned release contains it.
