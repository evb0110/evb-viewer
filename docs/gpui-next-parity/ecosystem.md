# GPUI UI ecosystem for EVB Viewer Next (research, 2026-12-21)

Scope: what GPUI 0.3.0 gives us, which component libraries fit our exact pin
(`gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`, vendored `gpui_platform_linux`
and `gpui_platform_macos` patches, Rust 1.100.0, MIT repository), how Zed's GPL
`ui` crate is organised, and the build/adopt options.

Registry root used below: `R = ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f`.

## 0. Key facts

| Fact | Evidence |
| --- | --- |
| `gpui` 0.3.0 published 2026-12-09 from the standalone repo `zed-industries/gpui`, commit `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`, Apache-2.0 | crates.io API `/api/v1/crates/gpui`; `R/gpui-0.3.0/.cargo_vcs_info.json`; `R/gpui-0.3.0/Cargo.toml` |
| Previous release 0.2.2 (2025-10-22). No 0.3.x patch release yet | crates.io API |
| `gpui-component` 1.1.0 (released 2026-12-21) and 1.0.0 (2026-12-14) depend on crates.io `gpui = "=0.3.0"`, not on a Zed git rev | crates.io `/api/v1/crates/gpui-component/1.1.0/dependencies`; `gpui-component-1.1.0/Cargo.toml` `[dependencies.gpui] version = "=0.3.0"` |
| A scratch crate with our exact pins, our two `[patch.crates-io]` vendored platform crates and `gpui-component = "=1.1.0"` resolves to one `gpui v0.3.0` and compiles | `cargo tree -i gpui` (single node; vendored paths shown); `cargo check` exit 0 on aarch64-apple-darwin (Mac, 1m34s cold) and x86_64 Linux on BGK via `fleet-preland --raw --snapshot` (exit 0, 1m37s, log shows `Checking gpui_platform_linux v0.3.0 (.../desktop/vendor/gpui_platform_linux)`) |
| Windows cross-check from the Mac failed in `gpui v0.3.0`'s own build script (needs the Windows SDK), not in gpui-component | `cargo check --target x86_64-pc-windows-msvc` exit 101, `failed to run custom build command for gpui v0.3.0`. Windows was not compiled; gpui-component's upstream CI builds `x86_64-windows-msvc` on `windows-latest` |
| Adding gpui-component adds 66 locked packages to our current lock (757 → 823 unique normal deps over all targets). One duplicate of note: `ashpd` 0.13 (gpui) + 0.14 (gpui-component) on Linux. No duplicate `gpui*` or `accesskit` crates | `cargo tree -d --target all`; `cargo tree --prefix none | sort -u | wc -l` in both trees |
| GNOME Wayland (Ubuntu 22.04 default session) has no `xdg-decoration`; GPUI then forces client-side decorations, and our current window draws no frame or title bar there | `R/gpui-0.3.0/src/window.rs:2036` requests `WindowDecorations::Server` by default; `R/gpui_platform_linux-0.3.0/src/linux/wayland/window.rs:2233-2250` falls back to `Client` when the server lacks the decoration manager; `desktop/src/workspace/window.rs:185-199` sets no decorations and draws no frame |

## 1. What GPUI 0.3.0 itself provides

Paths relative to `R`.

| Capability | Status in 0.3.0 | Where |
| --- | --- | --- |
| Overlays | `anchored()` (anchor corner, `position_mode`, `snap_to_window`, `snap_to_window_with_margin`) and `deferred()` (paint after the tree, `with_priority`). In-window only, clipped to the window | `gpui-0.3.0/src/elements/anchored.rs:52-100`, `deferred.rs:25,84`, example `examples/popover.rs` |
| Native popup windows | `WindowKind::AnchoredPopup(PopupOptions)` exists but only Wayland (`xdg_popup`) implements it. macOS, Windows, X11, Web return `PopupNotSupportedError` "so callers fall back to in-window popovers" | `gpui-0.3.0/src/platform.rs:3065-3093`; `gpui_platform_linux-0.3.0/src/linux/wayland/popup.rs`; rejections at `gpui_platform_macos-0.3.0/src/platform.rs:755-758`, `gpui_platform_windows-0.3.0/src/window.rs:453-455`, `gpui_platform_linux-0.3.0/src/linux/x11/window.rs:481-484` |
| Popover / menu primitives | `ManagedView` (= `Focusable + EventEmitter<DismissEvent> + Render`) and `DismissEvent`. No popover, context-menu or dropdown widget | `gpui-0.3.0/src/window.rs:728-746` |
| Tooltips | `.tooltip(builder -> AnyView)`, `.hoverable_tooltip(...)`, `.tooltip_show_delay(Duration)` on stateful divs. The tooltip content view is yours to style | `gpui-0.3.0/src/elements/div.rs:721-766` |
| Virtualization | `uniform_list` (fixed-height rows, `UniformListScrollHandle::scroll_to_item[_strict][_with_offset]`), `list` + `ListState` (variable heights, `ListAlignment`) | `elements/uniform_list.rs:22,80,150-201`, `elements/list.rs:23,53,148` |
| Scrolling | `ScrollHandle` (`scroll_to_item`), `track_scroll`, `overflow_*_scroll`, `on_scroll_wheel`. Only `scrollbar_width` layout reservation; no scrollbar element | `elements/div.rs:4377,4450,1595`; `styled.rs:64-69` |
| Text input | `EntityInputHandler` / `InputHandler` with `marked_text_range`, `replace_and_mark_text_in_range` for IME on all desktop platforms. No text-field widget; example `examples/input.rs` is the starting point | `src/input.rs:26-183` |
| Animation | `Animation::new(Duration)` with `repeat`, easing (`ease_in_out`, `ease_out_quint`, `bounce`, `pulsating_between`), `with_animation`, spring animations (`SpringAnimationElement`, `src/spring.rs`) | `elements/animation.rs:15-590` |
| SVG icons | `svg().path(..)` rendered via resvg, tinted by `text_color`; assets through `AssetSource` | `elements/svg.rs:30`, `src/svg_renderer.rs` |
| Drag and drop | In-app: `on_drag`, `on_drag_move`, `drag_over`, `can_drop`, `on_drop`. External files: `ExternalPaths`, `FileDropEvent`, implemented on macOS, Windows, X11 and Wayland | `elements/div.rs:359,591-638,1237`; `src/interactive.rs:715,758`; `gpui_platform_*/…` (FileDropEvent in macos/window.rs, windows/window.rs, linux x11/client.rs, wayland/client.rs) |
| Focus and tab order | `FocusHandle`, `track_focus`, `tab_stop`, `tab_index`, `tab_group`, `focus_visible` styling | `elements/div.rs:811-843,1341`; `src/tab_stop.rs`; `src/window.rs:588-599` |
| Accessibility | AccessKit 0.24 built in: `.role()`, `.aria_label()`, `.aria_description()`, `.aria_keyshortcuts()`, `.accessibility_id()`, active-descendant, `a11y_synthetic_children`. Adapters: `accesskit_macos`, `accesskit_windows`, `accesskit_unix` (AT-SPI) | `elements/div.rs:1356-1440`; `src/window/a11y.rs`; `gpui_platform_{macos,windows,linux}-0.3.0/Cargo.toml` |
| Title bar, macOS | `TitlebarOptions { appears_transparent, traffic_light_position }`; `WindowOptions::app_owns_titlebar_drag` (app drags via `start_window_move`, avoids AppKit double-click delay); `titlebar_double_click()` | `src/platform.rs:3053-3063`, `2843-2860`; `src/window.rs:3696,7967` |
| Title bar, Windows | `appears_transparent` hides the system caption. Hit testing through `.window_control_area(WindowControlArea::{Drag,Close,Max,Min})` mapped to `HTCAPTION/HTCLOSE/HTMAXBUTTON` in `WM_NCHITTEST` (Snap Layouts flyout on Max). The caption buttons are not drawn for you | `src/window.rs:767-776`; `elements/div.rs:772`; `gpui_platform_windows-0.3.0/src/events.rs:109,991-998,1106-1165` |
| Linux decorations | `WindowOptions::window_decorations: Option<WindowDecorations::{Server,Client}>`, `Window::request_decorations`, `window_decorations() -> Decorations::Client { tiling }`, `start_window_move`, `start_window_resize(ResizeEdge)`, `show_window_menu`, `set_client_inset`, `window_controls()`. X11 sets `_MOTIF_WM_HINTS`/`_GTK_FRAME_EXTENTS`; Wayland negotiates `zxdg_toplevel_decoration_v1`. The CSD frame, shadow, resize edges and buttons are app-drawn | `src/platform.rs:871-895,2905`; `src/window.rs:3141-3732`; `gpui_platform_linux-0.3.0/src/linux/x11/window.rs:1872-1971`, `wayland/window.rs:294-299,1207-1219,2223-2250` |
| Native menus | `cx.set_menus(Vec<Menu>)` with `MenuItem::{Separator, Submenu, SystemMenu(Services), Action{checked, disabled, os_action}}`, `OsAction::{Cut,Copy,Paste,SelectAll,Undo,Redo}`, `set_dock_menu`, `add_recent_document`. Real NSMenu bar on macOS (our vendored #761 fix). On Windows and Linux `set_menus` only stores the menus (`get_menus`) for an app-drawn menu bar | `src/app.rs:3164-3188`; `src/platform/app_menu.rs:4-330`; `gpui_platform_windows-0.3.0/src/platform.rs:971-977`; `gpui_platform_linux-0.3.0/src/linux/platform.rs:1046-1056` |
| OS context menus | None. No NSMenu popUp / TrackPopupMenu API in gpui or the platform crates | grep for `popUpMenu`, `TrackPopupMenu`, `context_menu` in `gpui-0.3.0/src` and `gpui_platform_*` returns nothing |
| Native views | `NativeView` embeds an `NSView` (macOS only; fails elsewhere) | `src/window/native_view.rs` |
| Dark mode | `window.appearance()`, `cx.window_appearance()`, `observe_window_appearance` | `src/window.rs:2977,3613`; `src/app.rs:2059` |
| Dialogs | `window.prompt(..)` (native alert), `cx.set_prompt_builder` for a custom renderer | `src/window.rs:7702`; `src/app.rs:3364` |

Not in GPUI: buttons, icon buttons, select/combobox, switch, slider, segmented control,
checkbox, tabs, menus, scrollbars, text field, toast stack, modal manager, resizable
panels, theme system, icon set, Windows caption buttons, Linux CSD frame.

## 2. Third-party component libraries

### 2.1 Overview

| Library | Latest (date) | License | GPUI dependency | Works with our `gpui =0.3.0` + vendored patches? |
| --- | --- | --- | --- | --- |
| **gpui-component** (GPUI Kit, `longbridge/gpui-kit`, formerly `longbridge/gpui-component`) | 1.1.0 (2026-12-21); 1.0.0 (2026-12-14); weekly 0.x before | Apache-2.0 (crate metadata and `LICENSE-APACHE`; GitHub shows NOASSERTION because the file carries a copyright header). Icons: Lucide, ISC (`gpui-kit-assets/LICENSE-LUCIDE`) | Default feature `gpui-pre` now selects official `gpui =0.3.0` (+ `gpui_sum_tree =0.3.0`); optional `gpui-fast` 0.1.24 fork. Derive macros come from `gpui-pre-macros =0.3.16`, a plain proc-macro crate (no runtime gpui), which resolves `gpui` via `proc-macro-crate` | **Yes, verified.** One `gpui v0.3.0` in the graph; `cargo check` passes on macOS arm64 and Linux x64 with our vendor patches. Its normal deps include no `gpui_platform*` crate, so the patches are transparent to it |
| gpui-base (same repo, unstyled layer) | 1.1.0 (2026-12-21) | Apache-2.0 | `gpui =0.3.0` optional, same scheme | Yes (compiled as part of the probe) |
| gpui-kit (facade re-exporting gpui + base + component + assets) | 1.1.0 | Apache-2.0 | pins `gpui =0.3.0` | Yes in principle (not separately compiled); not needed if we depend on gpui directly |
| gpui-router (`justjavac/gpui-router`) | 0.8.1 (2026-12-15) | MIT | `gpui ^0.3` | Compatible, but routing is not something we need |
| gpui-storybook, gpui-form (`stayhydated`) | 0.12.0 / 0.13.0 (2026-12-14) | MIT OR Apache-2.0 | `gpui-kit =1.0.0` | Compatible via gpui-kit; dev tooling, not UI parity |
| gpui-ui-kit / gpui-px (`pierreaubert/gpui-toolkit`) | 0.5.10 on crates.io (2026-01-11); repo pushed 2026-12-20 | ISC | crates.io: `gpui ^0.2`; repo main: a private git fork `sotf-gpui-toolkit-gpui` 0.2.3 | **No.** Second gpui runtime; impossible |
| adabraka-ui (`augani/adabraka-ui`) | 0.3.9 (2026-02-19), 505 stars | MIT | `adabraka-gpui ^0.5`, a GPUI fork (tray, hotkeys) | **No.** Different gpui fork; stale since February |
| gpui-nav | 0.1.1 (2025-10-15) | MIT | `gpui ^0.2.1` | No (0.2) and abandoned |
| Zed `ui`, `theme`, `component`, `platform_title_bar`, `ui_input`, `menu` | not published | GPL-3.0-or-later (each `Cargo.toml` in `~/oss-repos/zed/crates/*`) | Zed monorepo gpui | Cannot copy (license) and pulls `workspace`, `settings`, `project` |

### 2.2 gpui-component in detail

| Aspect | Finding |
| --- | --- |
| Repo | https://github.com/longbridge/gpui-kit, created 2024-06-13, 23.6k stars, 1,489 forks, 339 contributors, 45 open issues, last push 2026-12-21 |
| Cadence | Weekly releases: v0.10.0 11-16, v0.11.0 11-23, v0.12.0 11-30, v0.13.0 12-07, v1.0.0 12-14, v1.1.0 12-21 (GitHub releases). 648 commits in the 30 days to 2026-12-21 (GitHub commit search) |
| Stability promise | From 1.0: Kit API semver; GPUI upgrades (exact pin) only in 1.x minor releases with a "GPUI upgrade" section; patch releases never move GPUI API (v1.0.0 release notes) |
| History of the GPUI pin | ≤0.13 used `gpui-pre` 0.3.x, Kit-published snapshots of the Zed monorepo (`gpui-pre 0.3.16` = `zed@344bcda`). 1.0 switched to official crates.io `gpui =0.3.0`. So no Zed git rev to reconcile any more |
| Size | `gpui-component` 147,670 lines of Rust, `gpui-base` 185,117 lines (crate tarballs). Heavy optional features (tree-sitter languages, syntect, speech, webview) are off by default; default still pulls markdown, html5ever, lsp-types, ropey, notify, rust-i18n |
| Platforms | Upstream CI: aarch64-apple-darwin, x86_64-linux-gnu, x86_64-windows-msvc, wasm32 (`.github/workflows/ci.yml`). Code is pure Rust with `cfg(target_os)` branches; nothing arch-specific, so Windows arm64 / Linux arm64 should build, but upstream does not test them |
| Production use | Longbridge Pro desktop app (README) |
| Theming | `Theme` global with `ThemeMode` light/dark, `Theme::sync_system_appearance`, `Theme::change`, `ThemeRegistry` with JSON theme files and `watch_dir` hot reload, `ThemeConfig` / schema (149 public color tokens in `theme/theme_color.rs`), 21 bundled themes in repo `themes/`. `ActiveTheme` trait (`cx.theme()`) |
| i18n | `rust-i18n` with `locales/ui.yml` (en, zh-CN/HK/TW, ja, ko, ru, uk, fr, es, it, da, ar, pt-BR); `gpui_component::set_locale` |
| Init | `gpui_component::init(cx)` registers globals and key bindings for input, dialog, menu, list, table, notification, tooltip, etc. Windows must be wrapped in `gpui_component::Root` (owns dialog, sheet, notification and popup layers) |
| Accessibility | AccessKit roles/names/states on components, `accessibility_id` on every labelled component (1.1.0), tests via headless windows |

Component coverage against our target UI (modules in `gpui-component-1.1.0/src`, `gpui-base-1.1.0/src`):

| Target element | gpui-component | Notes |
| --- | --- | --- |
| Unified title bar with tabs beside traffic lights | `title_bar.rs` (`TitleBar`, sets `appears_transparent`, `traffic_light_position (9,9)`, `app_owns_titlebar_drag`, Windows caption buttons with `window_control_area`, Linux CSD buttons + `show_window_menu`), `tab/tab_bar.rs` (`TabBar`, drag reorder in 1.1) | Open issue #4598: on Windows the top resize band covers the caption buttons |
| Linux CSD frame | `window_border.rs` (shadow, insets, tiling-aware corners, `start_window_resize` edges) | Based on GPUI's `window_shadow` example (Apache) |
| Toolbar, dropdown buttons, tooltips | `toolbar.rs` (`Toolbar`, `ToolbarGroup`), `button/{button,dropdown_button,button_group,toggle}.rs`, `tooltip.rs` (with key-binding hint) | |
| Sidebar with icon tabs, resizable | `sidebar/`, `resizable.rs`, `dock/` | |
| Virtualized thumbnail list | `virtual_list.rs` (`v_virtual_list`, variable sizes), `list/`, plus GPUI `uniform_list` | Our thumbnails can stay on `uniform_list` |
| Settings dialog with real controls | `setting/` (`Settings`, pages, groups, searchable), `dialog/`, `select.rs`, `switch.rs`, `slider.rs`, `button/toggle.rs` (`ToggleGroup` = segmented), `checkbox.rs`, `radio.rs`, `input/` (IME, undo, RTL) | |
| Popover and context menus | `popover.rs`, `menu/{popup_menu,context_menu,dropdown_menu}.rs` (`ContextMenuExt`), `native_menu/` (OS-drawn NSMenu `popUpMenuPositioningItem` on macOS, `TrackPopupMenuEx` on Windows, in-window fallback on Linux) | Native context menus are something GPUI itself lacks |
| In-window menu bar for Windows/Linux | `menu/app_menu_bar.rs` built from the same `gpui::Menu` list | Fills the gap where `set_menus` only stores menus |
| Toasts | `notification.rs` (`Notification`, stack in `Root`) | |
| Status bar | `status_bar.rs` | |
| Dark mode | `Theme::sync_system_appearance` | |
| Scrollbars | `gpui-base/src/scrollbar.rs`, `scroll/` | GPUI has none |

Costs and risks of depending on it:

| Item | Detail |
| --- | --- |
| Upgrade coupling | Exact `gpui` pin on both sides. A GPUI bump (e.g. to take an upstream fix instead of a vendored patch) waits for a Kit minor release; they have shipped one per week. Our vendored patches stay independent because the Kit does not depend on platform crates |
| Dependency weight | +66 crates, ~330k lines compiled; duplicate `ashpd` on Linux; `notify` file watcher, markdown and HTML parsers linked by default. Exact binary-size delta not measured (needs a release LTO build) |
| Global behaviour | `init` installs key bindings and globals; `Root` must be the window root; `rust-i18n` locale must be set from our locale; debug builds enable its inspector |
| Look | shadcn-style defaults; matching Nuxt UI needs a `ThemeConfig` built from our Folio tokens (`desktop/src/shell/theme.rs`) and per-component style overrides |
| Fork option | `gpui-fast` (Longbridge GPUI fork) is optional; we must not enable the `gpui-fast` feature |

## 3. Zed's `ui` crate architecture (patterns only; GPL-3.0, nothing copied)

Read from `~/oss-repos/zed` at `0373366f43` (2026-10-29).

| Layer | Pattern |
| --- | --- |
| Crate split | `theme` (data: theme schema, registry, fallback themes, `ActiveTheme` trait giving `cx.theme()`), `ui` (stateless components), `menu` (shared actions: `SelectNext`, `Confirm`, `Cancel`), `component` (registry + preview gallery via `inventory`), `ui_input` (text field wrapping the editor), `platform_title_bar` (per-OS title bar: `platforms/platform_windows.rs`, `platform_linux.rs`) |
| Tokens | Semantic `ThemeColors` struct (surface, element hover/active/selected, border variants, text muted/accent/disabled) and a `Color` enum (`Default`, `Muted`, `Accent`, `Error`, `Disabled`, `Custom(Hsla)`, …) that components accept instead of raw colors. `ElevationIndex` (`Background`, `Surface`, `ElevatedSurface`, `ModalSurface`) maps to background + shadow + border together. `DynamicSpacing` scales with a UI-density setting; `rems_from_px` keeps sizes relative to the rem size; typography via `LabelSize`/`TextSize` |
| Traits | Small capability traits shared by components: `Clickable`, `Disableable`, `Toggleable` (`ToggleState`), `FixedWidth`, `VisibleOnHover`, `StyledExt` (elevation helpers), `CommonAnimationExt` |
| Components | Mostly `RenderOnce` builder structs (`#[derive(IntoElement)]`) that implement `ParentElement`/`InteractiveElement` where useful, rendered fresh each frame; state lives in the parent view |
| Buttons | One base `ButtonLike` (style + size + selection + disabled + tooltip + click), with `ButtonStyle::{Filled, Tinted, Outlined, Subtle, …}`; `Button`, `IconButton`, `ToggleButton`, `SplitButton` compose it |
| Tooltip | A small view built by helpers (`Tooltip::text`, `for_action`, `with_meta`) passed to GPUI's `.tooltip()`. `for_action` looks up the current key binding for the action so the tooltip shows the platform shortcut |
| Menus | `ContextMenu` is an entity (`ManagedView`) with item enum (entry, separator, header, submenu, custom), keyboard navigation through the shared `menu` actions, and actions dispatched to a focus context. `PopoverMenu<M: ManagedView>` is a custom `Element` that owns the open menu in element state, positions it with `anchored()` + `deferred()`, and closes on `DismissEvent`; `PopoverMenuHandle` lets other code toggle it. `RightClickMenu<M>` is the same element triggered by secondary click at the cursor |
| Tabs | `Tab` knows its `TabPosition` (first, middle with ordering, last) to draw borders, plus start/end slots and close side; `TabBar` has fixed start/end children and a scrollable middle with a `ScrollHandle` |
| Lists | `ListItem` with start/end slots, indentation, disclosure toggle, selected/hover states; `ListHeader`, `ListSubHeader`, `ListSeparator` |
| Modals | `Modal` with `ModalHeader`, `Section`, `ModalRow`, `ModalFooter`; a workspace-level modal layer owns at most one `ManagedView` modal and dismisses on `DismissEvent` |
| Title bar | Platform split: macOS pads for traffic lights; Windows draws caption buttons with Segoe Fluent Icons / MDL2 glyphs and marks them with `WindowControlArea`; Linux draws CSD buttons and resize edges when `Decorations::Client` |
| Previews | Every component implements a `Component` trait with a preview, registered for a gallery page; used for visual review |

## 4. Options

Target gaps used in the table: **Linux CSD** = drawn frame/title bar/buttons/resize on GNOME Wayland and undecorated X11; **Windows titlebar** = caption buttons and hit-testing with `appears_transparent`; **macOS menus** = full NSMenu bar (already available through `set_menus`) plus native context menus; **Win/Linux menu bar** = in-window menu bar from the same menu model.

| Option | What | Effort (1 engineer, to the listed target UI) | Risk | Platform gaps left |
| --- | --- | --- | --- | --- |
| **A. Adopt gpui-component as-is** (`gpui-component = "=1.1.0"`, default features) | Wrap windows in `Root`, call `init`, map Folio tokens into a `ThemeConfig`, replace ad-hoc controls with Kit components | 2–3 weeks integration; +2–3 weeks restyling to Nuxt UI parity | Medium. Upgrade coupling to weekly Kit releases (mitigated by 1.x semver and exact pin); ~330k lines of third-party UI code in the binary; global key bindings and Root ownership may conflict with our command dispatch and accessibility tree; visual defaults are shadcn, not Nuxt UI | None of the four: TitleBar + WindowBorder cover Linux CSD and Windows caption (minus open #4598), `native_menu` gives OS context menus on macOS/Windows (in-window on Linux), `app_menu_bar` covers Win/Linux. Win/Linux arm64 untested upstream |
| **B. Vendor a subset** (copy Apache-2.0 sources into `desktop/vendor/`, keep NOTICE and modification notes) | Take e.g. title_bar, window_border, button, tooltip, menu/native_menu, popover, select, switch, slider, toggle, notification, tab, resizable, scrollbar and their `gpui-base` dependencies | 3–5 weeks first extraction (the styled layer leans on `gpui-base`: focus trap, positioner, motion, a11y cache, theme tokens, root); 1–3 days per later upstream sync | Medium-high. No porting is needed because 1.1.0 already targets gpui 0.3.0, so vendoring only buys control and trimming; it creates a fork that drifts from a project making ~650 commits a month | Same coverage as A for what is copied; anything not copied (e.g. app_menu_bar) is a gap |
| **C. In-house layer on raw GPUI** following Zed's patterns (tokens → traits → `RenderOnce` components → `ManagedView` menus/popovers → per-OS title bar) | Extend `desktop/src/shell/theme.rs` into a token/elevation system and write each component | 9–14 weeks: buttons/tooltips/tabs/status bar 1–2 w; popover + context menu + select with keyboard and AccessKit 2–3 w; switch/slider/segmented/checkbox 1 w; scrollbars 1 w; toasts and modal layer 1 w; Windows caption buttons 1 w; Linux CSD frame and resize 1–2 w; in-window menu bar for Win/Linux 1–2 w; native context menus via objc2 NSMenu / Win32 `TrackPopupMenuEx` 1–2 w | High on schedule and on keyboard/a11y/edge-case quality; lowest dependency and upgrade risk; full control of look and accessibility tree | All four gaps are ours to build. Without that work: GNOME Wayland windows stay frameless, Windows has no caption buttons when transparent, Linux/Windows have no menu bar, no OS context menus anywhere |
| **D. Hybrid** | Depend on crates.io `gpui-component =1.1.0` for the hard, platform-specific and behaviour-heavy parts (TitleBar, WindowBorder, native_menu/PopupMenu, Popover, Select, Slider, Switch, ToggleGroup, Notification, Input, scrollbars, app_menu_bar); keep app-specific surfaces in-house (viewport, thumbnail rail on `uniform_list`, document tabs content, status text); one module owns the Folio → Kit `ThemeConfig` mapping so Kit and in-house parts share tokens | 3–5 weeks to parity | Medium-low. Same coupling as A, but the app's core views and accessibility do not depend on the Kit, so replacing a Kit component later is local. Exit path: drop to `gpui-base` (unstyled) or vendor (B) if the Kit diverges | Same as A |

Supporting observations for the choice:

1. The original blocker (a Zed git rev vs crates.io 0.3.0) no longer exists: since gpui-component 1.0.0 (2026-12-14) the default build uses official `gpui =0.3.0`, and our pins plus vendored patches resolve to a single gpui and compile on macOS arm64 and Linux x64.
2. The largest user-visible gap today is Linux: on Ubuntu 22.04 GNOME Wayland our window is undecorated because GPUI falls back to client-side decorations and we draw none. Both A and D close it on day one; C needs 1–2 weeks of frame, shadow, resize-edge and button work.
3. GPUI has no OS context menu and no Windows/Linux menu bar; gpui-component has both (`native_menu`, `app_menu_bar`).
4. gpui-component is Apache-2.0, compatible with our MIT repo when we keep its license and notices (our `desktop/notices` already tracks the vendored GPUI crates). Zed's `ui` is GPL-3.0 and can only inform the design.

## Recommendation

Option D. Add `gpui-component = "=1.1.0"` (default features, never `gpui-fast`),
wrap each workspace window in `Root`, and build one theme module that turns the
Folio tokens into the Kit `ThemeConfig`. Take the title bar and Linux window border
first, since they fix the frameless GNOME Wayland window. Then add menus,
popovers, settings controls and toasts. Keep the viewport, thumbnail rail and
document surfaces on raw GPUI with our own AccessKit semantics. Upgrade the Kit
only in step with a GPUI bump. Before committing to it, check three things on
the release build: binary size, a Windows x64/arm64 build on bgk-win11, and
issue #4598 (caption-button hit band).

## Method and evidence

| Step | Command / source | Result |
| --- | --- | --- |
| GPUI source | `R/gpui-0.3.0`, `R/gpui_platform_{linux,macos,windows,web}-0.3.0` (grep, file reads) | Cited above |
| crates.io metadata | `curl https://crates.io/api/v1/crates/<name>[/<ver>/dependencies]` | Versions, dates, dependency requirements above |
| GitHub | `gh api repos/longbridge/gpui-kit`, `/releases`, `/contributors`, `search/commits`, `search/issues`; `gh api repos/{augani/adabraka-ui,pierreaubert/gpui-toolkit,justjavac/gpui-router}` | Stars, cadence, licenses, CI matrix, open issues |
| Resolution | Scratch crate with our `[patch.crates-io]`, our `Cargo.lock` as the seed, `rust-toolchain` 1.100.0; `cargo tree -i gpui`, `cargo tree -d` | One `gpui v0.3.0`; +66 packages |
| Compile, macOS | `agent-env run --local --mem 8G --workers 4 -- cargo check -j 4` | exit 0, 0 errors, 386 units, peak 0.7 GiB |
| Compile, Linux x64 | `fleet-preland --raw --snapshot --include <probe> -- cargo check` on BGK | exit 0, vendored `gpui_platform_linux` used, peak 1.4 GiB |
| Compile, Windows | `cargo check --target x86_64-pc-windows-msvc` on the Mac | Blocked by `gpui` 0.3.0 build script (Windows SDK); not a gpui-component result |
| Zed | `~/oss-repos/zed` at `0373366f43` (read only) | Architecture notes above |

The scratch probe and downloaded crate sources were deleted after the checks.
