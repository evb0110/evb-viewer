# GPUI macOS backports

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_macos 0.3.0](https://crates.io/crates/gpui_platform_macos/0.3.0)
(SHA-256 `c824aeadb7d718d6407c7cb61912844a89e948085419446b641af737657d3afd`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.
Its `picker` gives `prompt_for_paths` a title and the file types to list.

`src/platform.rs` and the export of its two termination functions in
`src/gpui_platform_macos.rs` carry the menu, shutdown and pasteboard patches.
`src/events.rs` preserves the scroll momentum phase.

**Menu actions (EVB Viewer).** Each `NSMenuItem` owns its action as a `MenuCommand`
represented object. GPUI 0.3.0 keeps every action of every rebuilt menu, and the tables of
[GPUI #761](https://github.com/zed-industries/gpui/pull/761) look an action up by a tag that
the next build reuses, so a click in a menu that was open during a rebuild ran another
command. Next's `an_open_native_menu_keeps_its_actions_when_it_is_rebuilt` covers it.

**Window menu (EVB Viewer).** GPUI registers the window list only for a menu titled "Window".
`set_system_menus` registers it by its translated title.

**Open panel (EVB Viewer).** The panel keeps AppKit's default of resolving Finder aliases.
GPUI turns that off, and an alias to a PDF is then not selectable beside a list of types.

**Pasteboard text and pictures (EVB Viewer).** `Pasteboard::read` respects
`evb_pointer::clipboard::wanted()`: when both text and a picture are on the pasteboard
(such as Safari Copy Image), `Wanted::Text` reads only text, `Wanted::Picture` reads only
the best image format (PNG/JPEG/WebP/TIFF before GIF/BMP/SVG/ICO/PNM), and `Wanted::Any`
returns both entries (`[String, Image]`) so callers that take images see the picture while
text callers still read `item.text()`. Copied files (`NSFilenamesPboardType`) return `None`
for `Wanted::Picture` and never expose Finder's TIFF file icon as an image.
`pasteboard::tests` covers all cases.

**HTML beside the text (EVB Viewer).** `Pasteboard::write` offers the `metadata` of a
`ClipboardString` to every program as HTML, in place of GPUI's two private types, which are no
longer read back. Never put private data in it.

**Input method text.** `attributedSubstringForProposedRange:` returns an autoreleased string
([GPUI #959](https://github.com/zed-industries/gpui/pull/959)). GPUI 0.3.0 leaked each one.
It also wrote the adjusted range through `actualRange`, which AppKit may pass as NULL.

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
GPUI repeats a held drag from a timer, outside that scope, so the repeats of a
pen's drag arrived as mouse moves. A pen's drag is no longer repeated.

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

**Maximized state (EVB Viewer).** `is_maximized` compares the position as well as the size, so a
full-size window that was dragged aside is stored where it stands.

**Smallest window (EVB Viewer).** `src/window.rs` limits the smallest size to the free part of the
window's screen, again when the window or the screens change.

**Help search field (EVB Viewer).** `set_system_menus` names the Help menu to AppKit in every
language, beside the Window menu.

**Scroll log (EVB Viewer).** When interaction logging is enabled, `src/frame_log.rs` gives the
metal layer a subclass that asks each requested drawable for its `presentedTime`, and `src/window.rs`
marks display-link frames with their period so `evb_pointer::frames` can report presentation timing.
Without interaction logging none of it happens. `viewport::wheel::tests::watched_layer_reports_presentation_time` covers the layer.

**Window teardown autorelease pools (EVB Viewer).** `MacWindow::drop` (both its synchronous
teardown and its spawned `[window close]` / `[window autorelease]` foreground task),
`MacWindow::draw`, `MacWindow::set_background_appearance`, `MacWindow::set_title`,
`MacWindow::set_document_path`, `MacWindow::a11y_init`, and `MacWindow::a11y_tree_update` run
inside `autoreleasepool`. GPUI's Apple foreground dispatcher runs without an outer pool, so
`setDelegate:nil`, `[window autorelease]`, `[blur_view autorelease]`, and Metal drawables could
otherwise pin `GPUIWindow`, `GPUIView`, and `CAMetalLayer` in the caller's pool after close.
The hidden integration test `window_teardown` covers this without showing a window.

Run the vendored tests from `desktop/` with
`cargo test --locked -p evb-desktop -p gpui_platform_macos --lib -- termination_tests save_panel_tests`
and `cargo test --locked -p gpui_platform_macos --test window_teardown`.
Remove each patch, and the local notice entry with the last one, when the
pinned release contains it.
