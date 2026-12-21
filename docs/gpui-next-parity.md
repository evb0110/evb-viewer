# EVB Viewer Next: Stable parity ledger

Status: ACTIVE from 21 December 2026. Baseline `7c7a15f337`.

This ledger follows `docs/gpui-migration.md`: M00–M28 are done and Next shipped as `next-v0.1.636-nightly.20261221.1`. It covers what the migration did not reach:
- **Look and feel.** Make Next look and behave like Stable, including dark mode.
- **Dropped logic.** Restore hard-earned Stable logic that Next lacks, weakens or gets wrong.

## Evidence

The seven research reports are in `docs/gpui-next-parity/`. All of them were read at `7c7a15f337` without running either app.

| Report | Scope | Present | Partial | Missing | By design |
|---|---|---:|---:|---:|---:|
| `audit-viewer.md` (prefix **V-**) | Rendering, scrolling, zoom, gestures, selection; interactions, keys and context menus during fast scroll | 21 | 12 | 10 | 3 |
| `audit-editing.md` (prefix **ED-**) | Annotations, history, save and recovery, page mutation, dragging during scroll | 13 | 12 | 12 | 3 |
| `audit-processing.md` (prefix **PR-**) | OCR, scan cleanup, optimize, export, combine, print | 20 | 8 | 11 | 5 |
| `audit-sidebar.md` (prefix **SB-**) | Search, outline, thumbnails, links, history; thumbnails and context menus during fast scroll | 17 | 14 | 15 | 2 |
| `audit-workspace.md` (prefix **W**) | Tabs, windows, session, open errors, settings, shortcuts, updates, assistant | 18 | 11 | 12 | 3 |
| `inventory.md` | Surface-by-surface UI gaps, Stable primitives with their reka-ui parts, all 144 colour tokens in light and dark | | | | |
| `ecosystem.md` | GPUI 0.3.0 primitives, `gpui-component`, options A–D | | | | |

The reports cover 222 behaviours: 89 present, 57 partial, 60 missing and 16 different by design.

**Row references.** Rows are cited with their report prefix. `V-R01` is row R01 in `audit-viewer.md`; `SB-T1` is row T1 in `audit-sidebar.md`; `PR-P06` is row P06 in `audit-processing.md`. Stages are named `P00`–`P15` with no prefix.

**Reviews.** The plan was reviewed independently by GPT 6.3 Astra (high) and Gemini Neon (high). Section 7 lists the changes their reviews produced.

## 0. Decisions

**D30. Next matches Stable's look and dark mode (owner, 21 December 2026).**
- **Scope.** This revises D26. The owner said: "we should start working on ui to make it more like the stable version" and "Also match Stable's dark mode". Stable is the visual reference: layout, spacing, typography, colour tokens in light and dark, component shapes, menus and overlays.
- **Unchanged rules.** D26's behaviour rules still apply.
- **Unreachable details.** Where GPUI cannot reproduce a detail, record the difference in section 5 with a reason.
- **Rows brought into scope.** The D28 dispositions that cited D26 as their reason are back in scope: V-X02, ED-37, ED-38 and ED-39.
- **D27 amendment.** D27's verification relaxations are amended by section 1.

**D31. The Stable baseline is `7c7a15f337`.**
- **What counts.** An audit row counts when Stable at the baseline has the behaviour. Fixes that Stable later removed on purpose are not targets. Two examples: viewport compact previews, removed in #2374 and `45e6d03370` because of a HiDPI blur flash; and persistent assistant chats, made temporary in `2f9792d339`.
- **History as evidence.** Stable's history remains regression evidence.
- **Later Stable changes.** At each checkpoint in section 3, reconcile Stable PRs merged after the baseline under AS7 of the migration ledger. For each one, either add a row or record it as out of scope.
- **What stays.** D29 stays fully in force: separate profile, data, update channel, file associations and telemetry identity. Settings coverage (P09) must not read Electron's profile or change those decisions.

**D32. Component layer: a hybrid, conditional on P01.**
- **Library.** Depend on `gpui-component` (Apache-2.0, `longbridge/gpui-kit`), pinned exactly. Version 1.1.0 depends on crates.io `gpui =0.3.0` and resolves to one gpui with our vendored patches. It supplies window chrome, popovers, dropdown and context menus rendered in-window, dialogs, form controls, toasts and the Windows/Linux menu bar.
- **Own code.** The viewport, thumbnail rail, document views and their accessibility stay on raw GPUI.
- **One module.** `desktop/src/ui/` is the single owner of the theme mapping and the thin wrappers. Feature code never calls the library directly.
- **Wrapper rules.** Every wrapper takes caller-supplied, localized strings and Next's Phosphor icons, so the library's `rust-i18n` text (which has no de, nl or pt) and its Lucide icons never reach users.
- **Context menus with swatches** use the in-window popup menu, not the native menu.
- **Text editing stays.** Next's own text editor, `desktop/src/field.rs` (M03 bidi, IME and grapheme work), stays. A library input may replace it only after passing the M03/M24 bidi, grapheme, IME, undo, selection, accessibility and clipboard witnesses in all nine locales.
- **Licence.** Zed's GPL `ui` crate is an architecture reference only.

**D33. Torn pages: require the observable result, then the mechanism.**
- **Complete reveal.** A visible page's sharp raster appears only as a complete set over its paper shell. The thumbnail rail and read-ahead requests are excluded. Stable's rule is "never a sharp island on a softer base" (`createPdfDetailRaster.ts:301`).
- **Shells already paint.** Next already paints every placed page's paper shell in each frame (`viewport.rs:2514-2523`, V-R02 "present by construction"). So Stable's fling backdrop is not ported unless captured frames show a remaining void.
- **Reuse after a change.** After a Save, page operation or edit, a picture may stand in for a page only when page identity is proven through `PageMap::map`. The deleted-page fallback in `locate` (`history/pages.rs:153-166`) never qualifies. This covers rotation, reorder, deletion, changed annotations and linked views.
- **No preview layer.** Next does not add a low-resolution preview layer in the viewport (D31).

**D34. Data loss and wrong-page mutation come first.** Impact-1 rows land before any visual work merges in the same files. P00 holds them.

**D35. One owner for each shared mechanism.**
- **Gesture and momentum state:** P09. P07, P08 and P11 consume it.
- **Tile residency and stand-ins** (`tiles.rs`) for both viewport and rail: P10. P08 consumes them.
- **Revision-bound page targets:** P00. Every page command, dialog and context menu uses that one mechanism.
- **Command and action dispatch** (menus, shortcuts, palette): P05.
- **Overlay primitives:** P03.

A stage that needs a change to another stage's mechanism asks the owning stage, or waits for it. Stages working on the same mechanism run one after another, never in parallel.

## 1. Rules

1. **Acceptance.** Every stage lists its rows. "Done when" is the binding acceptance. Every Partial and Missing row in the reports appears in exactly one stage or in section 5 (see section 6).
2. **Verification lanes.**
   - **BGK.** KDE Wayland with Xwayland (`~/fleet-hosts.md`). It proves X11 and KDE Wayland behaviour only.
   - **GNOME decorations.** These need the isolated GNOME/Mutter lane built in P02.
   - **Windows.** Windows-only rows run on `bgk-win11`, which is allowed per stage for those rows (this amends D27).
   - **macOS.** macOS window rows run through the hosted macOS job after P02 extends its driver.
   - **Owner's Mac.** Nothing may appear on the owner's Mac.
3. **Hardware rows.** Physical trackpad momentum, Windows precision touchpads, pen tablets and spoken screen-reader output cannot be fully proven on these lanes. Such a row passes on deterministic event-trace tests plus the stage's lanes. The physical check is listed for owner sign-off under AS4. AX and UIA inspection is evidence of roles and names; it is not evidence of speech.
4. **Visual parity evidence** uses the P02 harness and the rubric in section 4.
5. **Saved output.** Every saved-output row is read back with an independent tool: qpdf, pypdf or Poppler. Every wrong-page row identifies the resulting pages by content markers.
6. **Landing.**
   - Land each change through `land-pr` with hosted CI, in small PRs.
   - Hold workflow-file merges while a release is in flight.
   - Keep the OCR quality gate, the G08 data-loss checks and the private-name denylist intact.
7. **Fixtures.** Use synthetic fixtures only. Private documents never enter commits, CI or PRs.
8. **Ownership.** Keep one owner for each state and lifecycle. Prefer deleting a redundant path over wrapping it.

## 2. Stages

Effort is in worker-days. "Needs" lists hard dependencies. Stages whose needs are met run in parallel, at most three at once, never two on the same mechanism (D35).

### P00. Data loss and wrong-page mutation

| Item | Rows | State |
|---|---|---|
| **Hotfix 1: wrong pages.** Selection follows page identity through drag, linked-view changes and undo/redo. Context menu targets are captured at open and invalidated when pages change. Commands are refused or remapped while a view shows an older revision. Crop, Print and Export dialogs carry their originating revision and remap or refuse on Apply. A remap older than the 32 kept move maps is refused, not folded from a partial chain. A failed reopen leaves the view's generation unchanged, so its stale pages cannot pass the check | SB-T1, SB-T2, SB-T3 (Astra R1, review 2 R01) | In flight |
| **Hotfix 2: quit.** Quit initiated by the OS keeps work: macOS `applicationShouldTerminate`, Windows end-session, Linux SIGTERM and SIGHUP. Pending checkpoint and crash draft are flushed through one shutdown owner | W42, ED-26 | In flight |
| **Hotfix 3: ink and notes.** Ink is split at the page edge instead of pinned to it or bridged across scroll gaps. Escape keeps a note's typed text | ED-01, ED-11 | In flight |
| Scan-cleanup preferences: merge edits made while loading; flush the debounced write on close; retry a failed write. A read error other than a missing file is not treated as an empty file (`scan/preferences.rs:180-185`), so the next write cannot drop other books' choices | PR-S03 | Queue |
| Recent files: a read error other than a missing file does not start an empty list that the next open then saves over the history (`workspace/recent.rs:131-135`) | W09, W10 | Queue |
| Optimize: re-check the source revision after the destination chooser closes (`viewport/controls/optimize.rs:759`) | PR-X07 | Queue |
| New annotations carry the author name (OS user by default; D29 still holds) | W25 (author part) | Queue |
| Kept-file notices after interrupted or conflicted saves | ED-24 | Queue |
| Settings quarantine: set a corrupt or newer file aside, start writable, tell the user | W24 | Queue |
| Cleanup completion reports lost accessibility tags | PR-S15 | Queue |
| A refused chmod no longer fails Save | ED-22 | Queue |
| Unreadable recovery data and a failed session claim are reported | W08 | Queue |
| Settings edits made during the final flush are drained | W26 | Queue |
| OCR start is blocked while a text-review Apply writes | PR-P06 | Queue |

Done when every item has landed with a test that failed before the fix, and a real-input or read-back check. Effort: 6 for the queue. Needs: none.

### P01. Component library gate

Work:
- **Wiring.** Add `gpui-component` behind `desktop/src/ui/` in a spike branch.
- **Workspace identity (Astra R2).** Today `session::workspaces()` finds windows by downcasting the root to `WorkspaceWindow` (`workspace/session.rs:392-430`; GPUI checks the exact root type). Wrapping the root in the library's `Root` must keep every window discoverable. Exercise all of these:
  - two dirty windows;
  - linked tabs;
  - tab-transfer rollback;
  - duplicate-file activation;
  - cancelled quit;
  - checkpoint recovery;
  - updater restart eligibility.
- **Size.** Compare binaries built with release LTO and codegen settings identical to the release workflow. Hosted CI turns LTO off, so its builds don't count. Report both the `evb-viewer-next` executable and the packaged artifacts against 0.1.636.
- **Builds.**
  - Windows x64 and arm64 on `bgk-win11`.
  - Linux arm64 and the rest through hosted CI.
  - `node desktop/scripts/notices.mjs --check FILE` passes with the new crates (the script requires the file argument).
- **Upstream issue.** Check upstream #4598: the top resize band blocks the Windows caption buttons.
- **Accessibility.** Confirm AccessKit output for library popovers and dialogs, including fresh accessibility IDs on reopen (migration ledger line 1979).
- **Keys and locale.** Library key bindings must not override Next's dispatch. The library locale is set from Next's locale.

Done when:
- all checks above pass;
- the executable grows by no more than 6 MB per target at equal settings;
- a spike window on BGK shows a library popover, menu and dialog driven by real input, with workspace discovery intact.

If the gate fails, use option B in `ecosystem.md` (vendor a subset under Apache-2.0, recorded in the notices) and re-estimate the overlay and chrome stages. Effort: 4. Needs: P00 hotfix 2.

### P02. Tokens, theme, fonts, harness and lanes

**P02a. Tokens, theme and fonts.**
- **Generated tokens.** Generate `desktop/src/ui/tokens.rs` from Stable's `app/assets/css/main.css`:
  - root and dark declarations;
  - component-local tokens, from a reviewed list of exceptions;
  - radii, spacing, type scale, shadows and motion.
  The generator lives in `scripts/`. UI scale is separate from display device-pixel ratio.
- **Drift check.** CI fails when the CSS and `tokens.rs` disagree. Add the CSS, and every component file that defines a listed component-local token, to the desktop sparse checkouts in `ci.yml` and `offload.yml`, and to `classify-changed-areas.mjs`. Include a deliberate CSS-change test that turns the check red.
- **Theme defects.** Fix:
  - text fields always drawn white with dark text and a red caret;
  - one scrim colour for both themes;
  - missing error, info, success, elevated and soft-accent tokens;
  - light canvas and selected colours that differ from Stable.
- **Font.** Embed the UI font: EVB Noto Sans as TTF or OTF, converted from Stable's woff2 subsets. Register it in the `notices.mjs` font receipts. Keep coverage and fallbacks for all nine locales. Stable's CSS names the family through an alias with unicode ranges, so register the converted faces under that family name and keep the subset routing.
- **Icons.** Register the sidebar tab icons' asset source (`viewport/comments.rs:503`).
- **Reveal helper.** Add `shell/reveal.rs` (Show in folder) for later stages (W44).

**P02b. Harness and lanes.**
- **Visual harness.** Launch Stable (hidden Electron session) and Next on BGK with the same synthetic fixture and window size. Capture named surfaces in light and dark at 100% and 200%, and write side-by-side sheets plus the section 4 rubric checks.
- **GNOME/Mutter lane.** An isolated GNOME/Mutter session on BGK (nested `mutter --wayland` or a VM) for decoration checks.
- **Hosted macOS driver.**
  - Find the window by process and layer, not by the exact title `"EVB Viewer Next"` (`Window.swift:73`), because P04 adds document names.
  - Add a mode for the title row, menu bar and AX checks.
  - Inject `NSEvent` scroll phase and momentum sequences.
  - Allow the workflow's branch filter for the parity branches.
- **Event traces.** Event-trace tooling that proves which scroll phase and momentum fields each platform delivers.

Done when:
- the drift check is red on a deliberate CSS change and green otherwise;
- a Next window on BGK switches light and dark, and every surface takes its Stable token. Document paper stays white in both themes, as in Stable;
- the harness produces sheets for the empty state and an open document;
- the GNOME lane shows Next's current decorations, confirming or refuting the missing title bar;
- the hosted driver runs the new mode.

Effort: 4 (P02a) and 5 (P02b). Needs: P01 (theme mapping).

### P03. Overlays: popover, menus, context menus, dialogs, toasts, tooltips

Rows: V-X01, ED-12, ED-33; inventory rows for menus, context menus, dialogs, toasts and tooltips.

Work:
- **Menus.** Replace the single modal list (`Panel::Commands`) with anchored dropdown menus: groups, separators, checkmarks, submenus, shortcut hints, roving focus and typeahead.
- **Context menus.**
  - Point-targeted, in-window, with colour swatch rows.
  - A menu captures its target when it opens: page, text selection, annotation, link or empty canvas. The target comes from layout geometry, through P00's revision-bound targets.
  - The menu closes when its document's page set changes.
  - Stable's sections: page, annotation, text-selection, outline and tab menus.
- **Dialogs.** Stable's AppModal layout: 32 rem, 12 px radius, serif title, description, footer buttons, focus trap and focus return.
- **Toasts.** A bottom-right stack, 5 s, with actions and Dismiss all, above the status bar, announced through a live region.
- **Tooltips.** 700 ms delay, label plus a muted shortcut, on every icon control.

Done when:
- no modal-list use remains;
- right-click at a point offers that point's actions, and they act on the captured target;
- keyboard-only operation reaches every item;
- AX and UIA show correct roles and names;
- the overlay sheets pass the section 4 rubric.

Effort: 6. Needs: P01, P02a; its page and context targets use P00 hotfix 1's mechanism, and its acceptance sheets need P02b.

### P04. Window chrome, tabs and titles

Rows: W16, W17, W20; inventory "Title bar and tabs".

Work:
- **macOS.** Transparent title bar with the traffic-light inset. Tabs sit in the 36 px title row starting 80 px from the left. The sidebar toggle and split menu sit at the row end. Drag and double-click regions follow the system setting.
- **Windows.** Custom caption with the library caption buttons and correct hit-testing.
- **Linux.** Client-side decorations wherever the compositor requests them, with resize edges and a window menu. Proven on the GNOME lane.
- **Tab strip.**
  - Stable's tab shape: icon close button on the active and hovered tabs, and `+`.
  - Drag within and across panes and to split edges (W16).
  - Tab context menu: Close, Close others, Close to the right, Show in folder, Move to a named window (W17).
- **Window title** names the document (W20).

Done when:
- the title-row sheets pass the rubric on macOS (hosted), Windows (`bgk-win11`), X11 and KDE Wayland (BGK) and GNOME (P02 lane);
- every tab-menu action passes a real-input check.

Effort: 5. Needs: P03, P02b. Runs together with P05 because the Windows and Linux menu bar sits in this chrome.

### P05. Native menus and one command and keymap path

Rows: W31, W32, W21; inventory "Native menu bar".

Work:
- **Menu bar.** All eight Stable menus, in this order:
  - the product menu (About, Services, Hide, Quit);
  - File, Edit, Pages, View, Annotate, Scan & OCR, Window and Help.

  On Windows and Linux use the library menu bar inside P04's chrome.
- **Key bindings.** Every app shortcut is a GPUI key binding bound to one action per command, so menus show accelerators and menus and keys share one dispatch path.
  - Remove the hand-matched table in `shell/commands.rs:425`, or keep it only for keys GPUI cannot bind, with a reason.
  - Add the missing shortcuts (W32).
  - Commands are isolated while IME composition or a dialog owns input.
- **macOS lifecycle.** The app stays running with zero windows, and a Dock click reopens a window (W21).
- **Menu rebuilds.** Keep M24's guarantee of one live menu set after many rebuilds.

Done when:
- every Appendix A command is reachable from the menu bar on each OS;
- each menu item shows Stable's shortcut;
- a test asserts that every menu action and its binding dispatch the same command;
- the Russian-layout shortcut checks pass on X11 and Windows.

Effort: 4. Needs: P01, P03.

### P06. Toolbar and status bar

Rows: inventory "Toolbar" and "Status bar"; SB-N1 is the page-field reference.

Work:
- **Toolbar.** Stable's three centred groups:
  - left: sidebar, search, the Save split button, Print, Undo and Redo;
  - centre: Back and Forward, first and previous page, the page field "n / N", next and last page, zoom out, the zoom value dropdown, zoom in, fit width and fit height;
  - right: hand, text select, comment, the Annotate and Scan & OCR dropdowns, fullscreen, assistant, settings and the overflow menu.

  Buttons are 36 px with Stable's states. Overflow collapses into "⋯" by width. The dropdowns use P05's actions.
- **Status bar.** Path with the reveal button (P02a), Size, Zoom, save state, and the version pill with its update state.

Done when the sheets pass the rubric at minimum width, 1280 px and 1920 px in both themes, and each control works with real input. Effort: 4. Needs: P03, P05.

### P07. Sidebar shell and panes

Rows:
- **Search:** SB-S3, S4, S5, S6, S9, S13.
- **Outline and links:** SB-B1–B7, L2, L3, L4, X2, X3.
- **Thumbnail rail:** SB-T4–T14, ED-30, ED-31.
- **Sidebar shell:** W34.

Work:
- **Shell.**
  - Resizable from 220 to 520 px (default 272), with retained width, a keyboard-operable resize handle and a slide transition (SB-T11, W34).
  - An icon tab row: comments, pages, bookmarks, search.
  - A heading with a count.
- **Pages pane.**
  - Virtual rows with a page number or printed label (SB-T10), a selection checkbox and the selection bar. Select All and Invert (SB-T9). Keyboard rail navigation (SB-T12). The page context menu (P03).
  - The collapsible "Number Pages" footer.
  - Rotated, mixed-size and annotated thumbnails, refreshed in linked views (SB-T13).
  - A placeholder under unrendered rows during a fling (SB-T14).
  - Scheduling as Stable: rows prepared 700 px ahead, rendering started 420 px ahead, 2–4 concurrent renders, sizes bucketed to 32 px, finished thumbnails kept (SB-T4, T5).
  - Rail follow as Stable: 700 ms cooldown after rail input, rendering deferred during viewport motion (SB-T6, using P09's motion state).
  - Thumbnails survive Save and page operations (SB-T7, using P10's stand-ins).
  - Edge auto-scroll while dragging (SB-T8, ED-30).
  - Dropping files on the rail inserts them at that slot (SB-T9, ED-31).
- **Search pane.**
  - Its own tab: the input, case, whole-word and regex toggles, a Search button, the hint, and results grouped by page with `dir="auto"` snippets.
  - Flags and the current hit survive a re-run (SB-S4).
  - Drift reconciliation (SB-S3).
  - Cancellation and index warm-up (SB-S5, S6).
  - Up-front invalid-regex message (SB-S9).
  - Stepping through hits doesn't flood Back history (SB-S13).
- **Bookmarks pane.**
  - A toolbar, the tree, the empty state and the context menu.
  - Bookmarks land at their saved position (SB-B1).
  - URI bookmarks open only `http`, `https` and `mailto`, on activation (SB-B2).
  - DjVu outlines show (SB-B3).
  - Collapse state is kept (SB-B4).
  - The keyboard row scrolls into view (SB-B5).
  - Stale selections are remapped (SB-B6).
  - Large trees are virtualized (SB-B7).
  - Labels use automatic direction.
- **Links.**
  - XYZ and FitH targets (SB-L2).
  - Named destinations and safe named actions (SB-L3).
  - External links pass the same safety rule (SB-L4).
  - A drag starting on a link selects text (SB-X2).
  - Selection auto-scroll in the sidebar's text lists (SB-X3).
- **Annotations pane.** Themed filter and rows.

Done when:
- every row passes a real-input check on BGK;
- Hebrew, Syriac and Arabic bookmark labels and search snippets render correctly;
- the sheets pass the rubric.

Effort: 10. Needs: P03, P02b, P09 (motion state), P10 (stand-ins). Thumbnail work starts after P10's stand-in interface lands.

### P08. Settings page controls

Rows: W25 (controls), inventory "Settings".

Work:
- **Page layout.** Settings is a page in a tab, as in Stable: search filter, sections, radio tables (theme, UI scale), the language select with flags, switches, text inputs and sub-panels.
- **Storage.** Every Stable preference that Next keeps in its own profile is present and persisted.
- **Feature behaviour** belongs to the stage that owns the feature (D35):
  - author name and annotation defaults: P11;
  - view mode and equalize widths: P10;
  - tab memory policy and diagnostics consent: P13;
  - Optimize on Save As: P12.

Done when every control persists across quit and relaunch, and the sheets pass the rubric. Effort: 3. Needs: P03, P02a.

### P09. Viewport input model

Rows: V-I01, I02, I03, I05, I07, L03, T01, T02, T03, X02; ED-02, ED-03, ED-04, ED-13; ED-05 (platform input part); the interaction matrix in `audit-viewer.md` section 5, with its keyboard and context-menu sub-tables.

Work:
- **Gesture and momentum model (owner, D35).**
  - A wheel gesture stream with phases and momentum on each OS.
  - GPUI's macOS backend drops `momentumPhase` (`gpui_platform_macos/src/events.rs:269-295`). Wire it through the vendored patch and register the patch in `notices.mjs`.
  - Windows and Linux use their available phase signals. The P02b traces show what each platform delivers.
- **Navigation.** A navigation command cancels the remaining momentum (V-I01). One flick turns at most one page in paged view (V-I02).
- **Zoom.** A pinch's momentum doesn't scroll the page (V-I03). New-scale renders wait for the zoom gesture to pause (V-I05).
- **Search reveal.** A pending search reveal is cancelled by the user's own scroll (V-I07).
- **Resize.** A resize restores the committed reading point (V-L03).
- **Selection.**
  - Selection survives its anchor page leaving the view (V-T01).
  - Edge auto-scroll follows Stable's curve (V-T02).
  - Shift-click extends (V-T03).
  - Copy returns full text for pages scrolled past.
- **Cursors.** I-beam over text and a pointer over links (V-X02).
- **Annotation gestures.**
  - A 6 px drag threshold (ED-02).
  - Clean commit or cancel when the window deactivates (ED-03).
  - A drop after scrolling lands under the pointer (ED-04).
  - Escape is layered: the gesture first, then the tool, without losing the style (ED-13).
- **Pointer identity and pen type.** GPUI mouse events carry neither (`interactive.rs:148-164`). Add pen and eraser identification through the vendored platform patches where the OS exposes it, as the input part of ED-05.
- **Shortcuts.** Every shortcut acts on the page under the viewport at that instant, and menu and key agree.

Done when:
- every matrix row has a passing real-input test on BGK;
- macOS phase and momentum rows pass event-trace tests on the hosted driver;
- Windows rows pass on `bgk-win11`;
- the physical trackpad, precision touchpad and pen checks are listed for owner sign-off.

Effort: 9. Needs: P00, P02b.

### P10. Rendering: no torn pages, no blank refills, large documents

Rows: V-R01, R04, R05, R06, R07, R08, R11, R12, R17, R18, L06; `audit-viewer.md` sections 2 and 3.

Work:
- **Complete reveal (D33)** over the paper shell, for visible pages only.
- **Scheduling.**
  - Direction-aware read-ahead (V-R04).
  - Stale requests are cancelled without cancelling other subscribers (V-R05).
  - Measure parallel decoding. The shared reader runs requests one at a time (`viewport/reader.rs:394-409`), so queueing more requests alone can't make decoding parallel.
- **Memory.** The visible set is always admitted, and the pool is sized from RAM. Visible rasters, retained stand-ins and GPU copies are budgeted together (V-R06).
- **Stand-ins (owner, D35).**
  - They survive Save, page operations and edits, with identity through `PageMap::map` (V-R07, ED-14 display part).
  - They are used for rotation (V-R08).
  - The rail consumes them (SB-T7).
- **Large documents.**
  - Open shows the first page before reading every page size (V-R11).
  - Per-frame geometry cost doesn't grow with page count (V-R12, `viewport.rs:1043-1077`).
- **DjVu fast scrolling.** Viewport first, leading-edge read-ahead, abort of off-screen work (V-R17).
- **Jumps** keep the old picture briefly (V-R18).
- **Zoom during a fling.** The old scale is shown stretched until the new scale is complete, anchored under the pointer.
- **Equalize page widths** (V-L06).
- **Ledger fix.** Correct the migration ledger's 180 ms zoom grace; the code uses 28 ms (`d47edd83f4`).

Done when, on BGK, with the 116-page synthetic CCITT book, the 21,601-page synthetic PDF and a DjVu book, flung forwards and backwards:
- **Frames:** no frame shows a partially tiled visible page (checked frame by frame).
- **Measured values:** recorded against Stable on the same lane, each within 1.5× of Stable or better:
  - first-page latency;
  - longest blank interval per page;
  - settle time;
  - input responsiveness.
- **Page indicator:** stays correct.
- **Large displays:** a 4K full-screen window and split panes show no refused visible tile.
- **Save and Undo:** cause no blank refill.
- **Recovery:** a forced tile failure recovers.
- **Gates:** G08, G09 and the M25 memory gates still pass.

Effort: 10. Needs: P09 (motion state), P00.

### P11. Editing parity

Rows: ED-05 (tool part), ED-06, ED-07, ED-08, ED-09, ED-10, ED-14, ED-23, ED-32, ED-34, ED-36, ED-37, ED-38, ED-39, and W25 (annotation behaviour part).

Work:
- **Pen tablet mode** (ED-05): pen draws, mouse selects, the eraser end erases, palm touches are blocked. Needs P09's pointer types.
- **Draw presets:** pen, pencil and marker (ED-06).
- **Multi-selection:** Shift or primary-click, Select All on a page, group move and delete (ED-07).
- **Comments on markups** (ED-08).
- **Text boxes** size themselves to their text (ED-09).
- **Resize:** 8 handles, rotation-aware, with aspect lock for images (ED-10).
- **Drag display:** the original is hidden under the drag ghost (ED-14).
- **Save refusals** are localized and offer Save As (ED-23).
- **Crop** by drawing a rectangle, with odd, even and range scopes (ED-32).
- **New Whiteboard** (ED-34).
- **Annotation import:** bounded and in the background for large documents (ED-36).
- **Note windows:** floating and draggable (ED-37).
- **Comments list:** creation time, style preview, match marks, kept scroll (ED-38).
- **Annotation style settings:** persisted (ED-39). The author name and default colour come from settings (W25).
- **Style editor:** Stable's, with a slider, fill control and swatches.
- **RTL text:** notes and text boxes render Hebrew, Syriac and Arabic correctly.

Done when every saved-output row passes with saved-file read-back, the other rows pass with real input, and the pen rows pass event-trace tests. Physical pen checks are listed for owner sign-off and do not block a Nightly (rule 3). Effort: 12. Needs: P03, P09 for ED-05, P08.

### P12. Processing, print, DjVu and update UI

**P12a. Engine, print and DjVu UI.**
- **Engine hints.** Send `cores` and live `memoryMb` with every engine request (PR-P08).
- **Inactivity timeout:** 30 minutes (PR-P07).
- **Warm engine child.** One warm engine child serves an OCR's preflight and recognition (PR-P09).
- **Optimize** can be hidden to the activity row (PR-X08). Optimize on Save As follows its setting.
- **Print dialog** as Stable's `PdfPrintDialog.vue`:
  - page-scope radio group;
  - layout and orientation grid sized for Dutch and Russian labels;
  - live sheet summary.
- **Print fidelity.**
  - Print starts from the active view mode (Next defaults to Single).
  - Descending ranges and the `2..5` syntax are accepted.
  - Per-page warnings are remapped to physical pages (PR-X03).
  - Output fixtures check the actual sheet counts.
- **DjVu UI:** the conversion banner, `DjvuConvertDialog` (metadata, source resolution, recommended and advanced presets, retry) and the conversion overlay.

**P12b. Scan-cleanup review.**
- Queue cleanup before detection finishes (PR-S04).
- Page findings with reasons, answers and a jump to the next flagged page (PR-S05).
- Multi-page and Apply to All edits (PR-S06).
- Spread cutter (PR-S07).
- Picture and fill zones (PR-S08).
- Auto-dewarp and its depth (PR-S09).
- Per-page skew (PR-S10).
- Per-page margins and placement (PR-S11).
- Preview zoom (PR-S12).
- Preview reuse and caching (PR-S13).
- The rail with run status and honest counts (PR-S14).

**OCR quality gates** stay unchanged.

Done when every row passes with real input on BGK, print sheet counts match Stable on the fixtures, and the OCR quality gate is green. Effort: 6 (P12a) and 14 (P12b). Needs: P03, P02a; P12b also needs P07 for the rail patterns.

### P13. Workspace and application

Rows: W04, W05, W10, W11, W12, W13, W15, W22, W38, W39, W44, and W25 (tab memory and diagnostics consent).

Work:
- **Open errors:** localized reasons and content-based format detection (W04, W05).
- **Startup and fatal errors:** dialogs with details (W11, W12).
- **Crash reporting:** behind consent, under Next's own telemetry identity (W13, D29).
- **Recent files:** remove, search and opened time (W10).
- **Failure toasts:** deduplicated, with details and Dismiss all (W15).
- **Background tabs:** follow the tab memory policy (W22).
- **Assistant:** the model choice persists (W38). The transcript is selectable and copyable, with Markdown and tool activity (W39).
- **Show in folder** everywhere (W44).
- **Update dialog:** Stable's `AppUpdatesDialog`, with Defer, Skip, Download and Install, progress, and stage-only announcements on direct-distribution builds. Linux development builds keep the updater off.

Done when every row passes with real input. Effort: 7. Needs: P03, P08.

### P14. Visual sweep and dark mode sign-off

Work:
- Run the harness over every surface in `inventory.md` section 3, plus the print, DjVu and update dialogs, in both themes at 100% and 200%.
- Fix each difference, or record it in section 5 with a reason.
- Run AX, UIA and AT-SPI inspection on the new components. List spoken output for owner sign-off.

Done when every surface passes the rubric or has a recorded difference, and the owner has reviewed the sheets. Effort: 4. Needs: P03–P13.

### P15. Next releases

**P15a. Early release.** Publish a Next Nightly through the protected workflow once P00's three hotfixes land; queue items ship in later Nightlies. Use the M28 contract: nine assets, the independent feed, Electron feeds unchanged, D24's installed-update and recovery checks. The installed-update check starts from the public 0.1.636 install, not from a predecessor built from the candidate's source.

**P15b. Final release.** Publish the same way after P14.

Each release is tied to a verified main revision. Effort: 1 each. Needs: P00 hotfixes 1–3 for P15a; P14 for P15b.

## 3. Order, checkpoints and estimate

```text
P00 ─┬────────────────────────────────→ P15a
     ├→ P01 → P02a ─┬→ P03 ─┬→ P04 ⇄ P05 → P06
     │              │       ├→ P08 → P11, P13
     │              │       └→ P12a
     │        P02b ─┤
     └→ P09 → P10 ──┴→ P07 → P12b
P03–P13 → P14 → P15b
```

Checkpoints: after P01, after P02b, after P10, and before P14. At each checkpoint:
- reconcile Stable changes made after the baseline (D31);
- update section 6;
- re-estimate.

**Estimate.** About 123 worker-days in total (115 plus 8 for the second review's rows). The critical path is P00 → P01 → P02 → P03 → P04/P05 → P06 alongside P09 → P10 → P07 → P12b → P14. With three workers that means about 9 weeks of calendar time. Re-estimate after P01 and P02b. If P01 falls back to option B, add 3–5 weeks.

P15a, the release with the data-loss fixes, ships within days.

## 4. Visual rubric

A surface passes when all of these hold:
- **Colours.** Every colour comes from a generated token. No colour is hard-coded outside `desktop/src/ui/tokens.rs`.
- **Geometry.** Positions and sizes match Stable within 2 logical px for controls and 4 px for containers, at 100% and 200%.
- **Text.** No text is clipped or truncated where Stable shows it in full. Check the longest locale (de, nl, ru).
- **Theming and icons.** No unthemed region in dark mode. No missing icon.
- **Contrast.** At least WCAG AA where Stable meets it.
- **Focus.** A visible focus ring on every focusable control, matching Stable's token.

The pixel difference is recorded for P14 review. It is not a gate.

## 5. Recorded differences

| Row or surface | Difference | Reason |
|---|---|---|
| V-R02 (fling backdrop) | Not ported | Next paints every page shell each frame (D33). Revisit only if frames show a void |
| PR rows marked "by design" in the report | As reported | D29 keeps Next's profile separate, so Stable's OCR models are not reused |
| Physical-hardware rows (trackpad momentum, precision touchpad, pen, spoken screen-reader output) | Event-trace evidence plus owner sign-off | AS4: no such hardware on the lanes |

## 6. Row accounting

Every Partial or Missing row and its owner:

| Report | Rows → stage |
|---|---|
| Viewer | R01 R04 R05 R06 R07 R08 R11 R12 R17 R18 L06 → P10 · I01 I02 I03 I05 I07 L03 T01 T02 T03 X02 → P09 · X01 → P03 |
| Editing | ED-01 ED-11 ED-22 ED-24 ED-26 → P00 · ED-02 ED-03 ED-04 ED-13 → P09 · ED-05 → P09 then P11 · ED-06 ED-07 ED-08 ED-09 ED-10 ED-14 ED-23 ED-32 ED-34 ED-36 ED-37 ED-38 ED-39 → P11 · ED-12 ED-33 → P03 · ED-30 ED-31 → P07 |
| Processing | S03 S15 PR-P06 → P00 · PR-P07 PR-P08 PR-P09 X03 X08 → P12a · S04 S05 S06 S07 S08 S09 S10 S11 S12 S13 S14 → P12b |
| Sidebar | T1 T2 T3 → P00 · S3 S4 S5 S6 S9 S13 B1 B2 B3 B4 B5 B6 B7 T4 T5 T6 T7 T8 T9 T10 T11 T12 T13 T14 X2 X3 L2 L3 L4 → P07 |
| Workspace | W08 W24 W26 W42 → P00 · W25 → P00 (author), P08 (controls), P10/P11/P12/P13 (behaviour) · W16 W17 W20 → P04 · W21 W31 W32 → P05 · W34 → P07 · W04 W05 W10 W11 W12 W13 W15 W22 W38 W39 W44 → P13 |

Rows a report marks "different by design" stay as decided unless D30 brings them into scope (ED-37–39, V-X02). The inventory's UI gaps are owned by P03–P08 and P12–P14 as listed in each stage.

## 7. Review changes

From the Astra review:
- dialogs that outlive a revision added to hotfix 1;
- the `Root` wrapper and workspace-discovery gate in P01;
- P14, and through it P15b, now depend on P09 and P10;
- the fling backdrop is conditional (D33);
- measured rendering acceptance plus V-R11 and R12;
- verification lanes corrected: BGK is KDE, plus a GNOME lane, a macOS momentum patch and hardware sign-off;
- `field.rs` kept (D32);
- print, DjVu and update scenarios added;
- a defined token generator;
- shared mechanism owners (D35);
- the baseline pinned (D31);
- D29 preserved in settings.

From the Neon review:
- library strings and icons supplied by Next (D32);
- size compared at equal LTO;
- the notices check;
- in-window swatch menus;
- the hosted driver's title matching;
- the CI sparse checkout;
- complete row accounting (section 6);
- DjVu, print and update UI;
- RTL text checks;
- P02 and P12 split;
- overlays before chrome;
- prefixed row IDs;
- the rubric;
- the estimate raised from 78 to about 115 worker-days.

### Second review

Fifteen GPT-6.2 Astra High reviews of `551c4eef8d`. Accepted items were checked against the code where they claim a Next defect. They bind their stage like any other row.

| Stage | Accepted |
|---|---|
| P00 | Hotfix 1: refuse remaps older than the kept move maps; a failed reopen keeps the old generation. PR-S03 and Recent: read errors are not empty files. Optimize re-checks the revision after its chooser |
| P02 | `notices.mjs --check FILE`. Component-local token files in the sparse checkouts. The font registered under Stable's alias family name. Paper stays white in dark |
| P03 | Toast lifetimes follow Stable: 5 s default, 10 s for failures, persistent notices stay until dismissed (PR-S15 and recovery failures use these) |
| P04 | Right-clicking an inactive tab does not activate it; only the chosen command does. Dragging a tab across panes and onto split edges works by drag, not only by menu; dropping the selected linkable PDF on its own pane edge opens a linked view, an inactive one moves. The system title bar setting chooses the window construction on all three platforms |
| P05 | Save As is enabled for a clean PDF (`shell/commands.rs:361` requires dirty). Menus follow Stable's platform and capability conditions, not a fixed list of eight. Edit > Undo and Redo act on a focused text field before the document. macOS: closing the last window no longer quits (`application.rs:371-375`) |
| P06 | Toolbar includes Undo, Redo, Back and Forward. A failed save stays visible and clickable for retry; Stable's order is saving, failed, then dirty or clean |
| P07 | Add top-level bookmark appends to the root whatever is selected, also after the last root is deleted (`viewport/bookmarks.rs:288-295` inserts after the selection). A pending rename follows its bookmark when a linked view changes the outline. A search rerun reuses the stored literal. SB-B1: new bookmarks use the page top, as Stable; following saved mid-page destinations is the gap. Thumbnail overscan and concurrency follow Stable's performance tier (700/420 px normal, 320/120 px low, 1/2/4 renders). Dock threshold 548 px. Comments ordered by page, creation time, then source order. W34 covers sidebar, pane splitter and assistant panel widths. Named-destination jumps during a coast are tested here, after P09 |
| P09 | A flick turns at most one page, but sustained drive keeps turning and fresh contact after momentum turns at once. Held paging steps from the pending target, not the painted page. Escape removes one layer per press: gesture, selection, then tool. Linux smooth scrolling is tested with real XI2 events |
| P10 | D33's bare-paper rule is stricter than Stable, which shows a partial sharp raster when nothing is underneath. Keep it as a deliberate improvement; test a cold shell and a painted base separately. Blank time is measured per visible page. An abandoned DjVu decode is cancelled like a PDF one |
| P11 | Undo of a FreeText edit restores its original appearance in the saved file. Re-applying an identical highlight is a no-op and keeps Redo. Annotation Select All is document-wide. A new text box keeps the chosen type size in the saved file |
| P12a | DOCX export has Stable's page scope dialog. Copy Lines keeps untouched lines and their separators. DjVu presets match Stable: recommended Compact sends subsample 2 (`output.rs:218` sends 1), plus compact small, balanced and archival at 4, 2 and 1. The print summary counts selected pages, as Stable. Print and raster-export ranges accept `5-2`, `2..5`, en and em dashes and empty fields. `cores` and `memoryMb` go on job requests only. Save As runs the optimize policy with its setting off, as Stable |
| P12b | Returning to a shown scan preview retires the pending one, so its late failure cannot replace the good preview |
| P13 | Stalled launch probes do not block later files. The 64-file cap counts distinct paths (`application.rs:92` counts before removing duplicates). An open that fails after a session restore keeps the file name and Retry. Assistant messages are keyed by item, so a second message does not overwrite the first. Each tab keeps its own assistant model choice. Update Skip also works after Download (`application/update.rs:319` admits it only before) |
| P14 | The locale check uses each surface's actual longest label, not a fixed locale list |
| P15a | Ships after the three hotfixes. Installed-update check starts from the public 0.1.636 |

Declined, one reason each:
- Windows 200% Auto scale witnesses, 4K tile-grid phase and RAM-tier matrices, high-contrast state sheets, semantic token audits: hardening with no observed failure.
- Per-row executable witness lists, extra acceptance lanes and the dependency graph rewrite: stages already require a failing-before test and real input; the two real graph gaps (P03, P15a) are fixed above.
- A BGK harness for live update offers and second-release withdrawal semantics: no failing path at the current release cadence; revisit if a withdrawal is ever needed.
- OS quit evidence beyond hotfix 2's real-signal checks and pen barrel-button cases: already in hotfix 2's scope, or hardware owner sign-off (rule 3).
- Duplicate window titles in the move-to-window menu: rare, and the list still names distinct windows by order.

## 8. Log

Newest last.
- 2026-12-21 · Research · Seven reports at `7c7a15f337`. Hotfixes started for SB-T1–T3 (extended to dialogs), W42/ED-26 and ED-01/ED-11.
- 2026-12-21 · Second review · Fifteen reviews triaged (section 7). Retention and failed-reopen cases sent to hotfix 1. Estimate 123 worker-days.
