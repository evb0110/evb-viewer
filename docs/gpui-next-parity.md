# EVB Viewer Next: Stable parity ledger

Status: ACTIVE from 21 December 2026. Baseline `7c7a15f337`.

This ledger follows `docs/gpui-migration.md`: M00–M28 are done and Next shipped as `next-v0.1.636-nightly.20261221.1`. It covers what the migration did not reach:
- **Look and feel.** Make Next look and behave like Stable, including dark mode.
- **Dropped logic.** Restore hard-earned Stable logic that Next lacks, weakens or gets wrong.

The work runs in three parallel tracks (section 2) and ships in rolling Nightlies (section 3).

## Evidence

The seven research reports are in `docs/gpui-next-parity/`. All of them were read at `7c7a15f337` without running either app. They are the specification: a stage lists its rows and only what the reports do not say.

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

**Row references.** Rows are cited with their report prefix. `V-R01` is row R01 in `audit-viewer.md`; `SB-T1` is row T1 in `audit-sidebar.md`; `PR-P06` is row P06 in `audit-processing.md`. Stages are named by track: `A1`–`A7`, `B1`–`B6`, `C0`–`C10`.

**Reviews.** The plan was reviewed independently by GPT 6.3 Astra (high) and Gemini Neon (high), then by fifteen further reviews. Section 7 lists what changed.

## 0. Decisions

**D30. Next matches Stable's look and dark mode (owner, 21 December 2026).**
- **Scope.** This revises D26. The owner said: "we should start working on ui to make it more like the stable version" and "Also match Stable's dark mode". Stable is the visual reference: layout, spacing, typography, colour tokens in light and dark, component shapes, menus and overlays.
- **Unchanged rules.** D26's behaviour rules still apply.
- **Unreachable details.** Where GPUI cannot reproduce a detail, record the difference in section 5 with a reason.
- **Rows brought into scope.** The D28 dispositions that cited D26 as their reason are back in scope: V-X02, ED-37, ED-38 and ED-39.

**D31. The Stable baseline is `7c7a15f337`.**
- **What counts.** An audit row counts when Stable at the baseline has the behaviour. Fixes that Stable later removed on purpose are not targets. Two examples: viewport compact previews, removed in #2374 and `45e6d03370` because of a HiDPI blur flash; and persistent assistant chats, made temporary in `2f9792d339`.
- **Later Stable changes.** At N4 and in the final sweep (C10), reconcile Stable PRs merged after the baseline under AS7 of the migration ledger. For each one, either add a row or record it as out of scope.
- **What stays.** D29 stays fully in force: separate profile, data, update channel, file associations and telemetry identity. Settings (C8) must not read Electron's profile or change those decisions.

**D32. Component layer: a hybrid.**
- **Library.** Depend on `gpui-component` (Apache-2.0, `longbridge/gpui-kit`), pinned exactly. Version 1.1.0 depends on crates.io `gpui =0.3.0` and resolves to one gpui with our vendored patches (`ecosystem.md`). Use it for everything it has: window chrome and the Linux frame, the Windows and Linux menu bar, popovers, dropdown and context menus rendered in-window, dialogs, form controls, settings pages, resizable panels, toasts, tooltips, scrollbars and the Markdown view.
- **Own code.** The viewport, thumbnail rail, document views and their accessibility stay on raw GPUI.
- **One module.** `desktop/src/ui/` is the single owner of the theme mapping and the thin wrappers. Feature code never calls the library directly.
- **Wrapper rules.** Every wrapper takes caller-supplied, localized strings and Next's Phosphor icons, so the library's `rust-i18n` text (which has no de, nl or pt) and its Lucide icons never reach users.
- **Context menus with swatches** use the in-window popup menu, not the native menu.
- **Text editing stays.** Next's own text editor, `desktop/src/field.rs` (M03 bidi, IME and grapheme work), stays. A library input may replace it only after passing the M03/M24 bidi, grapheme, IME, undo, selection, accessibility and clipboard witnesses in all nine locales.
- **Licence.** Zed's GPL `ui` crate is an architecture reference only.
- **Fallback.** If C1 cannot wire the library without breaking workspace discovery or a target build, use option B in `ecosystem.md` (vendor a subset under Apache-2.0, recorded in the notices) and re-estimate C2–C5.

**D33. Torn pages: require the observable result, then the mechanism.**
- **Complete reveal.** A visible page's sharp raster appears only as a complete set over its paper shell or its old picture. The thumbnail rail and read-ahead requests are excluded. Stable's rule is "never a sharp island on a softer base" (`createPdfDetailRaster.ts:301`).
- **Shells already paint.** Next paints every placed page's paper shell in each frame (`viewport.rs:2514-2523`, V-R02). Stable's fling backdrop is not ported unless captured frames show a remaining void.
- **Reuse after a change.** After a Save, page operation or edit, a picture may stand in for a page only when page identity is proven through `PageMap::map`. The deleted-page fallback in `locate` (`history/pages.rs:153-166`) never qualifies. This covers rotation, reorder, deletion, changed annotations and linked views.
- **No preview layer.** Next does not add a low-resolution preview layer in the viewport (D31).

**D34. Data loss and wrong-page mutation come first.** Impact-1 rows land before any other work merges in the same files. C0 holds them.

**D35. One owning track for each shared mechanism.** A track that needs a change to another track's mechanism asks the owner. It does not build a private copy.

| Mechanism | Owner | Consumers |
|---|---|---|
| Gesture and momentum state; wheel, pointer and key handlers | A | B (rail follow, zoom during a fling) |
| Selection, link targets and the external-URL rule | A | C (context menus, bookmarks) |
| Annotation model, history and saved output | A | C (context menu actions) |
| Tile residency, stand-ins, complete reveal and the memory pool, for viewport and rail | B | A (ED-14) |
| Layout geometry and anchors | B | A, C |
| Engine requests and document jobs | B | |
| Revision-bound page and context targets (hotfix 1's mechanism) | C | A, B |
| Command and action dispatch, keymap, menus | C | A, B |
| Components, overlays, tokens and theme (`desktop/src/ui/`) | C | A, B |
| Settings storage | C | A, B |
| Windows, tabs, session and shutdown | C | B (W22) |
| Releases, workflows and packaging | C | |

**D36. Three tracks (21 December 2026).**
- **Track A, GPT-6.3 Astra, persistent effort.** Input model, selection, editing correctness and saved output, search correctness, open errors. Astra may use GPT-6.1 Terra low subagents for mechanical parts.
- **Track B, Gemini Neon.** All performance work: rendering, tiles, memory, large documents and the thumbnail rail. Also processing and scan-cleanup review. Neon may use Gemini Helium subagents for simple parts and up to two parallel Neon subagents for complex ones.
- **Track C, the orchestrator (Claude Opus with Opus and Sonnet workers).** The visible UI stream, the hotfixes and the safety queue, integration and every release.
- **Scope discipline.** A stage is finished at its "Done when". A case that its rows and fixtures do not reach is logged in one line in section 8 and left out of the PR. A performance problem found by A or C goes to B.

**D37. Rolling Nightlies (owner, 21 December 2026).** This replaces the two-release model.
- **Trigger.** The orchestrator cuts a Next Nightly through the protected workflow whenever one or more stages, or a coherent part of one, have landed on main and main is green.
- **Contract.** The M28 contract: nine assets, the independent feed, Electron feeds unchanged, D24's installed-update and recovery checks. One dispatch, by the orchestrator only, with one release in flight. The installed-update check starts from the previous public Next. For N1 that is the public 0.1.636 install.
- **Cost.** About half a worker-day each. A release adds no checks of its own.

**D38. A fourth track (owner, 21 December 2026).** The owner allowed "one more neon track to speed up".
- **Track D, Gemini Neon (a second thread).** Takes four of C's stages: the C0 safety queue (not the hotfixes), C8 settings storage and pages, C7 bookmarks and C9 assistant, update dialog and whiteboard. Same subagent allowance as Track B. Stage IDs, rows and "Done when" stay as written in 2.4.
- **Why.** C ran at about 2 wd per day under the two-worker limit, not the 3 assumed, which put it past day 18. Moving 13.5 wd leaves C with 32.5 wd: hotfixes, C1–C6, C10, the `viewport.rs` split and releases.
- **Unchanged.** C still owns `ui/`, theme, menus, windows, tabs, session and releases. D asks C for a crate, a command or a wrapper change (D35).

**D39. A fifth track (owner, 21 December 2026).** The owner allowed "one more neon implementer".
- **Track E, Gemini Neon (a third Neon thread).** Takes C4 menus and the command path, C5 toolbar and status bar, and C6 sidebar shell, in that order, with Track B's subagent allowance. C6's Search tab PR (handoff 12) comes early in C6.
- **What C keeps.** Hotfixes (done), C1 (done), C2, C3, C10, releases and coordination: about 18.5 wd.

**D40. One Opus fewer, one Neon more, and the whole fleet (owner, 21 December 2026).** The owner asked to "use one Opus less and one Neon more" and opened Kubuntu and the Mac to the tracks.
- **Track F, Gemini Neon (a fourth Neon thread).** The C2 Opus worker stopped after #2684, #2685 and #2691. F takes the rest of C2: the drawn title row (#2703), the menu-bar slot (#2723), Windows caption hit-testing on the vendored `gpui_platform_windows` (#2705) and the hosted macOS capture. C keeps C3 (Opus), C10, releases and coordination. New work defaults to Neon.
- **B6 to Track D.** D finished C0, C7, C8 and C9, so it took B6 (PR-S04 to PR-S14). B keeps B2–B5. PR-S14 waits for B4.
- **A6 before A5.** A6 lands on its own. Only A5's Search UI waited for C6's Search tab (#2718).
- **Hosts.** Headless builds and tests go to the Mac first, under 27 GB of swap and the 15% disk floor, then to BGK, Kubuntu (working hours) and the VPS. Nothing on the Mac opens a window or takes input. Window and real-input lanes stay on BGK and the Windows guests.
- **Landing.** A topic branch never tracks `origin/main`. B1 (`8f4aa6fe75`, `e0302372c5`) and C5 PR 1 (`295cc42ee1`) reached main by fast-forward without PR CI. Later main runs covered them, and `git-publish` now gets a guard.

**D41. Desktop focus.** Until desktop parity is stable, `DESKTOP_FOCUS: 'true'` runs only the desktop and policy lanes on push. Full CI runs daily at 03:15 UTC, and its failures auto-file `ci-daily-failure` issues that close on green. Stable, Electron and Android releases require a green full run. The Android and web GPUI rewrite comes after desktop (#2756).

**D42. Extract `evb-ui` after the programme.** After the programme, extract `desktop/src/ui/` into an `evb-ui` crate. Until then, `desktop/src/ui/README.md` documents the API (#2766).

**D43. Pre-Nightly Stable diff.** Before each Nightly, diff `app/ electron/ packages/ server/ native/` since the previous Nightly and port Stable behaviour changes. Engine changes flow in automatically.

**D44. Fast scrolling beyond Stable (non-gating).** A scrollbar page bubble, an idle background preview cache for the page list (~5 KB/page, schema v2 with intrinsic `/Rotate` and aspect-preserving fit inside 512 px height, keyed by content hash) and a faint page number on a sheet that is late. Slow and medium reading speeds read two views ahead, so visible pages enter already sharp. No preview stands in for a page. When pages pass faster than 6 views a second and one in view is late, the page column fades in 120 ms into one plain strip with a page number that stands still. It fades back once, when the motion is below 4 views a second and the pages are sharp, or 400 ms after the view stops. Pages that are ready in time never go through this.

**D45. Fast-platform push, slower platforms at breakpoints.** Develop on the fastest platform per push. Slower platforms run at breakpoints: before each Nightly, daily on main when it changed, and at release. One declarative lane table drives this (in progress).

**D46. Proven rules into docs at C10.** Rules proven here go into `AGENTS.md` (about 3 lines) and docs at C10. The CI code should make them obvious, and `AGENTS.md` only explains.
- **Candidate rule (release freeze):** run release tooling from an up-to-date `origin/main`; no `.github/` merges until publish completes.

**D47. Simplification guardrails.** Where it is easy, cheap and safe, simplify hack-laden logic instead of carrying it forward:
- find why a workaround exists before removing it, and add a regression test;
- behaviour stays unchanged unless the change is the fix;
- at most half a day, and local;
- protected areas: save, data loss, G08, OCR, crash recovery, file grants, updater, release and signing;
- no refactors during a release freeze;
- the PR lists what was removed, the bugs it fixed, the tests and net lines;
- bigger work is proposed first and goes to a post-programme backlog.
- **Post-programme backlog:**
  - split the Start page out of `viewport/controls/view.rs` (Track D) and retire `Panel`'s legacy row indirection (Track E / C);
  - split `viewport/scan.rs` into `viewport/scan/{mod,rail,preview,overlays,controls}.rs` (Track D);
  - drop the `cx.try_global::<gpui_component::theme::Theme>()` fallback in `ui/toast.rs` once workspace tests call `ui::install(cx)` (Track D / E);
  - unify title-row right-end reservation between pane actions and `InWindowMenuBar` (Track F / E).

**D48. Continuous Fit Width ignores extreme width outliers and normalizes same-shape wrong-DPI scans (deliberate difference from Stable ADR 0006).** In Next, when `equalizePageWidths` is off in continuous layout (at every zoom except Fit Height): (1) any page wider than `2×` the document's median page width whose aspect ratio `h / w` is within `±10%` of the median page aspect (wrong-DPI scans of normal book pages) receives a view-only per-page downscale (`median_width / width`) via `LayoutCache::page_scales`, while selection, links, annotations, search hits, and printing keep using real PDF page coordinates; (2) continuous Fit Width takes each row shape's median row width (single/facing, after rotation) and fits the widest row `<= 2×` that median (inclusive with `1e-6` float tolerance), so different-shape wide foldouts do not shrink the Fit Width scale and scroll sideways instead, while ordinary pages stay centred and re-centre automatically via `visible_horizontal_bounds`. Ordinary mixes (portrait+landscape A4 `1.41×`, A4+A3 foldouts `2×`), majority-wide documents, paged mode, Fit Height, manual zoom of ordinary/foldout pages, and explicit `equalizePageWidths` keep their existing behaviour. Stable's code is not changed.

**D49. Make Pages the Same Size (Next-only PDF vector page-size equalization).** Next adds `Make Pages the Same Size...` in the Pages menu (below Crop), rewriting mismatched page sizes into uniform 1/72-inch user space via an incremental vector-only `equalizePageSizes` engine operation (`native/pdf-page-ops/src/equalize_sizes.rs`). Pages are bucketed in O(N) within `±1 pt` by visible size, orientation, and `/VP` measurement-viewport presence (`readPageSizes` flags `hasViewport: true`), then grouped by result relative to the chosen target (default: most common size; also A4, Letter, or Custom) into up to 6 rows (`Already this size`, `Same shape, will be resized`, `Slightly different shape, margins added`, `Different orientation`, `Different shape`, and `Has a measuring scale`), each with a page count, size range, short page list, expandable virtualized breakdown of distinct sizes, and a visible `Resize` / `Leave alone` segmented control. The dialog uses standard `ui::Select`, `ui::SegmentedControl`, and `Field` controls (with decimal comma/dot input) and displays sizes in `mm` by default (`in` for US English, with `mm`/`in`/`pt` selectable; points internally). Groups within `<= 35%` aspect ratio and same orientation default to `Resize` (uniform isotropic fit, centred, never stretching or cropping; noting blank margins when aspect differs by `> 3%`); opposite orientation, `> 35%` aspect difference, and `/VP` measurement-viewport pages default to `Leave alone`. When all pages already share one size, the dialog shows that notice, keeps the target selector active, and enables Apply when the chosen target differs from the current size (e.g. all-Letter to A4). `/UserUnit` alone was rejected because Poppler (`pdftoppm`/`pdfinfo`) and macOS CoreGraphics (`sips`) ignore `/UserUnit`, ISO 32000 restricts `/UserUnit >= 1.0`, and `/UserUnit` cannot centre margins; instead, the engine folds and removes any input `/UserUnit`, clips to `src_view` whenever the scaled page does not fill the target box or has an inset crop, wraps balanced `/Contents` in deduplicated `q M cm [clip] ... Q` (extra `Q`s for open `q`; `M cm [clip]` with no `q` and no suffix for underflow `Q`, avoiding Form XObjects so tagged MCIDs stay intact, with `viewer_flatten` isolating underflow pages for burned-in annotations), transforms `MediaBox`/`CropBox`/`BleedBox`/`TrimBox`/`ArtBox`, annotations, widgets, valid appearances (preserving empty/invalid appearances like invisible signatures), borders, `/RD`, `/DA`, `/B` article beads, explicit local destinations across links/outlines/named dests/`OpenAction`, drops stale `/Thumb`, shares cloned page-level `/Pattern` and `/Resources` objects across pages by `(id, matrix)` (leaving pages alone and reporting them when a Form XObject without its own `/Resources` uses a page pattern), and updates `/StructTreeRoot` `/Layout /BBox` attributes. Running twice with the same target is a no-op with zero nested wrappers. Completion reports resized and skipped counts in a toast. It runs as one undoable `PageOp::EqualizeSizes` edit with live progress and Cancel through `pilot_edit` and the normal Save / Save As conflict, recovery, and signed/protected guards (identical to Crop). Stable's app and Electron code are untouched.

## 1. Rules

1. **Acceptance.** A stage's rows are its audit rows plus its accepted second-review items in section 7. "Done when" is the binding acceptance. Every Partial and Missing row has an owning stage or a section 5 entry (see section 6).
2. **Tests.** A fix lands with a test that failed before it. A user-visible change is also checked once with real input on BGK, in the PR that lands it.
3. **Lanes (D27).**
   - **BGK** (KDE Wayland with Xwayland) is the working lane for windows and real input.
   - **Windows-only and macOS-only rows** are checked once, in their stage, on the CI-built executable: Windows on `bgk-win11`, macOS through the hosted macOS job.
   - **Owner's Mac.** Nothing may appear on the owner's Mac. It runs builds and windowless checks only.
4. **Hardware rows.** Physical trackpad momentum, Windows precision touchpads, pen tablets and spoken screen-reader output cannot be proven on these lanes. Such a row passes on state tests with synthetic events plus its stage's lane. The physical check is the owner's use of the Nightly and never blocks (AS4).
5. **Saved output.** Every saved-output row is read back with an independent tool: qpdf, pypdf or Poppler. Every wrong-page row identifies the resulting pages by content markers.
6. **Kept protections.** The G08 data-loss checks, the OCR quality gate, the scan-cleanup oracles, D29 and the private-name denylist stay intact.
7. **Fixtures.** Use synthetic fixtures only, shared by all tracks. Private documents, titles, paths and host addresses never enter commits, CI, PRs or this ledger.

## 2. Tracks

Effort is in worker-days (wd). Day 1 is 22 December 2026 and days are weekdays. A day range assumes the track's own parallelism: about 1.5 wd per day for A, 2.5 for B and 3 for C.

### 2.1 Files

Each track lists its hot files. PRs stay inside them.

| Track | Hot files under `desktop/src/` |
|---|---|
| A | `viewport/wheel.rs`, `viewport.rs` (input handlers), `selection/`, `selection.rs`, `viewport/editor.rs`, `viewport/annotations.rs`, `viewport/figures.rs`, `viewport/styles.rs`, `viewport/controls/crop.rs`, `pilot_edit.rs`, `pilot_edit/kinds.rs`, `history/`, `viewport/find.rs`, `search/`, `djvu.rs`, `main.rs`; `vendor/gpui_platform_*/src/events.rs` |
| B | `tiles.rs`, `ledger.rs`, `layout.rs`, `viewport.rs` (pipeline functions), `viewport/reader.rs`, `viewport/health.rs`, `viewport/thumbnails.rs`, `viewport_djvu.rs`, `engine.rs`, `jobs/`, `output/`, `print.rs`, `ocr/`, `scan/`, `viewport/scan.rs`, `viewport/export.rs`, `viewport/controls/{ocr,optimize,output}.rs`, `workspace/document_scan.rs`, `workspace/document_ocr.rs` |
| D | `workspace/recent.rs`, `shell/settings.rs`, the Start page, `viewport/bookmarks.rs`, `assistant/`, `application/update.rs`, `updates.rs`, the whiteboard, and the files each C0 queue row cites |
| C | `ui/`, `shell/` (except `settings.rs`), `field.rs` (look only), `workspace/` (except the two files above), `application/`, `viewport/controls.rs`, `viewport/controls/{view,sheet,numbering,combine,protected}.rs`, `viewport/tab.rs`, `viewport/pages.rs`, `viewport/comments.rs`, `viewport/bookmarks.rs`, `assistant/`, `store/`; `Cargo.toml`, `desktop/scripts/`, `.github/workflows/`, `vendor/gpui_platform_macos/src/platform.rs` |

Shared files:
- **`viewport.rs`** stays one file (the planned pure-move split was cancelled on 21 December: A and B edit different functions and their edits merged without conflicts, so a move would only force rebases). Owners by function: the wheel, pinch, key and mouse handlers are A's; `prepare`, `place`, `plan`, `send_requests`, `frame` and `painted` are B's; the rest (open, reply, `render`) is C's.
- **`viewport/tab.rs::reopen`** is C's. B adds the tile carry (V-R07) and A the search carry (SB-S4) as one small PR each.
- **`application.rs`** is C's for lifecycle. A6 owns the open queue and error mapping in it.
- **C0 queue items** in A's and B's files land on days 1–3, before those tracks reach the files.

### 2.2 Track A · GPT-6.3 Astra · 24.5 wd · days 1–17

**A1. Gesture and momentum** · 4 wd · days 1–3
- Rows: V-I01, I02, I03, I07, and the rows of the fast-scroll matrix (`audit-viewer.md` section 5) that follow from them.
- One wheel gesture stream with phases and momentum in `viewport/wheel.rs`. GPUI's macOS backend drops `momentumPhase` (`gpui_platform_macos/src/events.rs:269-295`): pass it through the vendored patch and register the patch in `notices.mjs`. Windows and Linux use the phase signals they have.
- Expose one `Motion` state (moving, coasting) for B.
- Done when:
  - state tests replay phase and momentum sequences in each platform's shape;
  - on BGK with real input, a page-field jump, a link and a search hit issued during a scroll burst land and stay, and a paged-mode flick turns one page;
  - one hosted macOS run injects a momentum sequence and shows the phase reaches Next.

**A2. Selection, pointer and links** · 3 wd · days 3–5
- Rows: V-T01, T02, T03, X02; SB-X2, X3 (the same fix as V-T02), L2, L3, L4.
- Copy returns the full text of a selection whose pages scrolled past. Edge auto-scroll speeds up with the distance past the edge.
- External links open only `http`, `https` and `mailto`, through one helper that C7 reuses for bookmarks.
- Add the point hit test (page point, annotation, selection, link) to C's context target.
- Done when, on BGK with real input: a drag from page 1 past the bottom edge onto page 3 copies the full text; a drag that starts on a link selects it; each link kind in the synthetic link fixture lands as in Stable; a `file:` or `javascript:` link does not open.

**A3. Annotation gestures** · 1.5 wd · days 5–6
- Rows: ED-02, ED-03, ED-04, ED-13; ED-14 (the original is hidden under the drag ghost).
- Done when each row passes with real input on BGK, and a jittery click leaves the document clean with no undo entry.

**A4. Editing and saved output** · 8.5 wd · days 6–12
- Rows: ED-06, ED-07, ED-08, ED-09, ED-10, ED-23, ED-32, ED-37, ED-39; W25 (default annotation colour).
- Order: the saved-output rows first (ED-09, ED-08, ED-07, ED-10, ED-23), then ED-32, ED-37, and ED-06 and ED-39 with Stable's style editor (slider, fill control, swatches).
- Logic lands on the existing row controls. The style editor, the crop dialog and the note windows move to C's wrappers when those exist.
- Done when every saved-output row is read back from the saved file (rule 5), the other rows pass with real input on BGK, and one fixture shows a Hebrew, a Syriac and an Arabic note and text box rendered correctly.

**A5. Search correctness** · 2.5 wd · days 12–13
- Rows: SB-S3, S4, S5, S6, S9, S13.
- Done when: on a synthetic OCR fixture whose indexed text differs from the view's text, every hit is painted and scrolled to; a regex search keeps its flags and current hit through a page operation; a superseded query stops its lookup; an invalid regex is refused before indexing, in the user's language; stepping through hits adds one Back entry.

**A6. Open and startup errors** · 2 wd · days 14–15
- Rows: W04, W05, W11, W12.
- Done when: each refusal in the synthetic bad-file set (missing, empty, HTML named `.djvu`, no pages) names its cause in the user's language; a forced startup failure shows a message instead of a silent exit (BGK, and once on `bgk-win11`); after a forced panic the next launch says what happened and what it restored.

**A7. Pen tablet mode** · 3 wd · days 15–17 · does not gate the final Nightly
- Rows: ED-05; W25 (pen settings).
- Eraser tool and tablet mode: pen draws, mouse selects, the eraser end erases, palm touches are blocked. GPUI mouse events carry no pointer type (`interactive.rs:148-164`): add pen and eraser identification through the vendored platform patches where the OS exposes it. Pressure stays out (D28).
- Done when the mode rules pass state tests with synthetic pointer types and a mouse-driven check on BGK. The physical pen is the owner's check (rule 4).

### 2.3 Track B · Gemini Neon · 32.5 wd · days 1–15

**B1. Complete reveal and scheduling** · 3.5 wd · days 1–3
- Rows: V-R01, R04, R05, R17. This is the owner's main complaint: pages torn into tiles during a fast scroll.
- Complete reveal under D33, for visible pages only. During a zoom the old scale stays, stretched and anchored under the pointer, until the new scale is complete.
- Measure 2 and 3 requests in flight. The shared reader runs requests one at a time (`viewport/reader.rs:394-409`). Adopt more only if settle time improves.
- Until A1's `Motion` lands, "moving" means "scrolled within the last 120 ms".
- Done when, on BGK, with the 116-page synthetic CCITT book, the 21,601-page synthetic PDF and a DjVu book, flung forwards and backwards:
  - no captured frame shows a partially tiled visible page;
  - settle time and blank time per visible page are no worse than before the change, measured with the existing harness on the same lane;
  - the page indicator stays correct, and G08, G09 and the M25 memory gates pass.

**B2. Memory and stand-ins** · 4 wd · days 4–6
- Rows: V-R06, R07, R08; ED-14 (no blank refill after an edit); W22.
- The visible set is always admitted and the pool is sized from RAM. Visible rasters, retained stand-ins and GPU copies are budgeted together.
- Done when: Save, Undo, a page operation, a rotation and an annotation edit show no blank refill in captured frames; a 4K full-screen window and split panes show no refused visible tile; a background tab released under the tab memory policy resumes at its page and zoom; the memory gates pass.

**B3. Large documents and layout** · 3.5 wd · days 4–6
- Rows: V-R11, R12, L03, L06; ED-36; W25 (default view mode, equalize widths).
- Done when, on the 21,601-page synthetic PDF: the first page shows before the page-size read ends; frame cost at rest matches the 116-page book; pages draw before the annotation import ends, and a capped import says so. A resize burst near the document end returns to the committed reading point. Equalize page widths matches Stable on a mixed-size fixture.

**B4. Thumbnail rail** · 3 wd · days 7–9
- Rows: SB-T4, T5, T6, T7, T8, T9, T10; ED-30, ED-31; inventory "Pages pane" rows (label, checkbox, selection bar).
- Rail follow uses A1's `Motion`. The page context menu uses C3's menu and C's page targets.
- Done when, on the 21,601-page PDF: a rail fling fills several rows at a time and keeps finished ones; the rail does not blank after Save or a page operation; a reorder drag reaches a slot beyond the visible rail; files dropped on the rail land at that slot, checked by content markers.

**B5. Processing, print and DjVu** · 6.5 wd · days 7–10
- Rows: PR-P07, PR-P08, PR-X03; W25 (Optimize on Save As).
- Print dialog as Stable's `PdfPrintDialog.vue`: page-scope radio group, layout and orientation grid sized for Dutch and Russian labels, live sheet summary. Print starts from the active view mode.
- DjVu UI: the conversion banner, `DjvuConvertDialog` (metadata, source resolution, presets, retry) and the conversion overlay.
- The OCR, Optimize and Output dialogs move to C's dialog wrapper.
- Done when every row passes with real input on BGK, print sheet counts match Stable on the fixtures, and the OCR quality gate is green.

**B6. Scan-cleanup review** · 12 wd · days 10–15
- Rows: PR-S04 to PR-S14.
- Order: S04, S05, S06 (workflow), then S09, S10, S11 (per-page controls), S07, S08 (overlays), S13, S12 (preview), S14 (the rail, reusing B4's rows).
- Done when every row passes with real input on BGK on one synthetic scan fixture, and the OCR quality gate and the scan-cleanup oracles stay green.

### 2.4 Track C · orchestrator · 46 wd · days 1–18

Under D38, Track D (Gemini Neon) runs the C0 queue, C7, C8 and C9 below; under D39, Track E (Gemini Neon) runs C4, C5 and C6. The orchestrator keeps the hotfixes, C1–C3, C10 and releases.

**C0. Hotfixes and safety queue** · 4.5 wd for the queue · days 1–3

| Item | Rows | State |
|---|---|---|
| **Hotfix 1: wrong pages.** Selection follows page identity through drag, linked-view changes and undo/redo. Context menu targets are captured at open and invalidated when pages change. Commands are refused or remapped while a view shows an older revision. Crop, Print and Export dialogs carry their originating revision and remap or refuse on Apply. A remap older than the 32 kept move maps is refused, not folded from a partial chain. A failed reopen leaves the view's generation unchanged, so its stale pages cannot pass the check | SB-T1, SB-T2, SB-T3 | Done (#2665) |
| **Hotfix 2: quit.** Quit initiated by the OS keeps work: macOS `applicationShouldTerminate`, Windows end-session, Linux SIGTERM and SIGHUP. Pending checkpoint and crash draft are flushed through one shutdown owner | W42, ED-26 | Done (#2659) |
| **Hotfix 3: ink and notes.** Ink is split at the page edge instead of pinned to it or bridged across scroll gaps. Escape keeps a note's typed text | ED-01, ED-11 | Done (#2661) |
| Scan-cleanup preferences: merge edits made while loading; flush the debounced write on close; retry a failed write. A read error other than a missing file is not treated as an empty file (`scan/preferences.rs:180-185`), so the next write cannot drop other books' choices | PR-S03 | Landed (#2663) |
| Recent files: a read error other than a missing file does not start an empty list that the next open then saves over the history (`workspace/recent.rs:131-135`) | W09, W10 | Landed (#2663) |
| Optimize: re-check the source revision after the destination chooser closes (`viewport/controls/optimize.rs:759`) | PR-X07 | Landed (#2667) |
| New annotations carry the author name (OS user by default; D29 still holds) | W25 (author part) | Landed (#2667) |
| Kept-file notices after interrupted or conflicted saves | ED-24 | Landed (#2666) |
| Settings quarantine: set a corrupt or newer file aside, start writable, tell the user | W24 | Landed (#2663) |
| Cleanup completion reports lost accessibility tags | PR-S15 | Landed (#2667) |
| A refused chmod no longer fails Save | ED-22 | Landed (#2666) |
| Unreadable recovery data and a failed session claim are reported | W08 | Landed (#2666) |
| Settings edits made during the final flush are drained | W26 | Landed (#2663) |
| OCR start is blocked while a text-review Apply writes | PR-P06 | Landed (#2667) |

Done when every item has landed with a test that failed before the fix. The author name is read back from a saved file. The four notices (ED-24, W24, W08, PR-S15) are checked in one BGK session.

**C1. Library, tokens, theme and font** · 5.5 wd · days 1–4
- **Library.** Add `gpui-component` on main behind `desktop/src/ui/` and wrap each workspace window in its `Root`. `session::workspaces()` finds windows by downcasting the root (`workspace/session.rs:392`), so every window must stay discoverable. Library key bindings must not override Next's dispatch. The library locale is set from Next's locale. Needs hotfix 2 merged.
- **Tokens.** Generate `desktop/src/ui/tokens.rs` from the root and dark declarations of Stable's `app/assets/css/main.css`, with radii, spacing, type scale, shadows and motion. A script test in the existing scripts lane fails when the CSS and `tokens.rs` disagree. Component-local tokens are added by hand when a surface needs one. This part needs no library and starts on day 1.
- **Theme defects.** Fix the white text fields with a red caret, the single scrim colour, the missing error, info, success, elevated and soft-accent tokens, and the light canvas and selected colours that differ from Stable.
- **Font.** Embed EVB Noto Sans as TTF or OTF, one file per style, under Stable's family name. Register it in the `notices.mjs` font receipts.
- **Icons.** Give the sidebar tab icons an asset source (`viewport/comments.rs:503`).
- Done when:
  - the session tests pass with `Root`, and two windows, a tab transfer and a cancelled quit work with real input on BGK;
  - hosted CI builds its targets, one `ci:offload` run builds the arm64 targets, and `node desktop/scripts/notices.mjs --check FILE` passes;
  - a Next window on BGK switches light and dark and every surface takes its Stable token, with document paper white in both themes;
  - the executable's growth is read from the next Nightly's assets against 0.1.636. Above 6 MB, turn off unused library features before the following Nightly.

**C2. Window chrome, tabs and titles** · 5.5 wd · days 3–7
- Rows: W16, W17, W20; inventory "Title bar and tabs". Starts when C1's library PR lands. The tab context menu follows C3's menu.
- The hosted macOS driver finds the window by process and layer, not by the exact title (`Window.swift:73`), in the same PR that adds document names to the title.
- Done when:
  - on BGK (X11 and KDE Wayland) the drawn title row matches Stable in both settings of the system title bar, and move, resize, maximize and the window menu work with real input;
  - one nested Mutter smoke shows the drawn frame under GNOME. If it cannot run on BGK, it is listed in section 5 for the owner;
  - on `bgk-win11` the caption buttons hit-test correctly (upstream issue #4598), and the hosted macOS job captures the title row;
  - every tab-menu action, and a tab drag across panes and onto a split edge, pass a real-input check.

**C3. Overlays** · 5.5 wd · days 3–8
- Rows: V-X01, ED-12, ED-33, W15; inventory rows for menus, context menus, dialogs, toasts and tooltips. Starts when C1's library PR lands.
- PR order: menus and tooltips, dialogs, toasts, then context menus.
- A context menu captures its target when it opens (page, text selection, annotation, link or empty canvas) and closes when its document's page set changes.
- `Panel` and `Sheet` give way to the dialog wrapper. Each track moves its own dialogs (A4, B5). C moves the rest and deletes both when the last user is gone.
- Done when: no command list is shown as a modal; a right-click at a point offers that point's actions and they act on the captured target; the keyboard alone reaches every item; AT-SPI shows correct roles and names on BGK.

**C4. Menus and one command path** · 4 wd · days 1–4 for macOS, the Windows and Linux bar with C2
- Rows: W21, W31, W32; inventory "Native menu bar".
- Every app shortcut is a GPUI key binding bound to one action per command. Remove the hand-matched table in `shell/commands.rs:425`, or keep an entry only for a key GPUI cannot bind, with a reason. Commands stay isolated while IME composition or a dialog owns input. M24's guarantee of one live menu set holds.
- The macOS part needs no library. Windows and Linux use the library menu bar, built from the same menu list, inside C2's chrome.
- Done when: every command in the migration ledger's Appendix A is reachable from the menu bar on each OS with Stable's shortcut shown; a test asserts that each menu action and its binding dispatch the same command; the Russian-layout shortcut check passes on X11 and once on `bgk-win11`.

**C5. Toolbar and status bar** · 4 wd · days 6–9
- Rows: W44; inventory "Toolbar" and "Status bar". Needs C3's menus and C4's actions.
- Add `shell/reveal.rs` (Show in folder) here. C2 and C8 use it.
- Done when the screenshot pairs match at minimum width, 1280 px and 1920 px in both themes, and each control works with real input.

**C6. Sidebar shell and panes** · 3 wd · days 8–10
- Rows: W34, SB-T11, ED-38; inventory "Sidebar shell", "Search pane" (its own tab), "Annotations pane", and the collapsible "Number Pages" footer.
- The library's resizable panel serves the sidebar, the pane splitter and the assistant panel.
- Done when the widths resize by mouse and keyboard and persist, the pairs match, and one fixture shows Hebrew, Syriac and Arabic labels and snippets rendered correctly.

**C7. Bookmarks** · 2.5 wd · days 9–11
- Rows: SB-B1 to SB-B7; inventory "Bookmarks pane". URI bookmarks use A2's URL helper.
- Done when every row passes with real input on BGK, including a DjVu outline and a tree large enough to need virtualization.

**C8. Settings and Start page** · 3.5 wd · storage on day 4, pages on days 8–10
- Rows: W25 (controls and storage), W10; inventory "Settings" and "Empty / welcome".
- **Storage first.** One early PR adds every Stable preference that Next keeps, so A and B can read their keys. D29 leaves out the default-viewer prompt and the usage count. Diagnostics consent waits for W13 (section 5).
- **Pages.** Settings is a page in a tab, built on the library's settings pages. The Start page gets remove, search and opened time for recent files.
- Done when every control persists across quit and relaunch, and the pairs match.

**C9. Assistant, update dialog, whiteboard** · 3 wd · days 11–13
- Rows: W38, W39, ED-34. The transcript uses the library's Markdown view.
- Update dialog as Stable's `AppUpdatesDialog`: Defer, Skip, Download and Install, progress, and stage-only announcements on direct-distribution builds. Linux development builds keep the updater off.
- Done when every row passes with real input on BGK.

**C10. Final sweep** · 1.5 wd · days 16–18
- Run the pairs over what changed since each stage's own check, in both themes. Fix each difference or record it in section 5.
- Reconcile later Stable changes (D31) and update section 6.
- Done when every surface in `inventory.md` section 3 matches or has a recorded difference, and the owner has seen the final Nightly.

**Releases** · 3.5 wd · seven at half a day each (section 3).

### 2.5 Handoffs

A consumer never waits. It does the "Meanwhile" and swaps when the interface lands.

| # | From → to | Interface or PR | Lands | First used by | Meanwhile |
|---|---|---|---|---|---|
| 1 | C → A, B | Hotfixes 1 and 3 merged | day 1–2 | A3; B4's page menu | A starts in `viewport/wheel.rs`, B in `tiles.rs` |
| 2 | C → A, B | `desktop/src/ui/` wrappers: library wired (C1), then menu, tooltip, dialog, toast (C3) | days 3–8 | A4 (style editor, crop dialog, note windows), B4 (checkbox, page menu), B5 and B6 (dialogs and controls) | Land the logic on the existing `Panel` and `Sheet` rows, restyle later |
| 3 | C → A, B | `ui/tokens.rs` | day 3 | Any new surface | Use `shell/theme.rs` as today |
| 4 | C → A, B | Settings keys (C8 storage PR) | day 4 | A4, A7, B2, B3, B5 | A constant with Stable's default |
| 5 | C → A, B | A new command or shortcut (C4) | on request | A7 (pen mode), B3 (equalize), B4 (Select All, Invert) | The command runs from the existing dispatch without a shortcut |
| 6 | A → B | `Motion` (moving, coasting) from A1 | day 3 | B1 (zoom during a fling), B4 (rail follow) | "Scrolled within the last 120 ms" |
| 7 | A → C | Point hit test for the context target (A2) | day 5 | C3's context menus | C3 ships menus, dialogs, toasts and the tab, page and outline menus first |
| 8 | A → C | External-URL helper (A2) | day 5 | C7 (URI bookmarks) | URI bookmarks stay inert |
| 9 | B → A | Stand-ins across an appearance change (B2) | day 6 | ED-14 | A3 hides the original under the ghost. B2 removes the blank refill. Neither waits |
| 10 | B → C | Equalize page widths in the layout (B3) | day 6 | C5's zoom menu | The menu item is added when B3 lands |
| 11 | C → B | Sidebar width (C6) | day 10 | B4's thumbnail sizes | The fixed 200 px |
| 12 | C → A | Search pane in its own tab (C6, one PR in `viewport/find.rs`) | day 10 | A5 | A5 starts after it. No overlap |

### 2.6 Integration

1. **Small PRs.** Each track lands small PRs to main through `land-pr`, with auto-merge on green CI and one review round. Rebase on main at least daily and before every push.
2. **Releases.** Only the orchestrator dispatches releases and merges workflow files. Workflow-file merges wait while a release is in flight.
3. **Another track's file.** Tell the owner track first and keep the PR to the lines needed. A mechanism change is the owner's to make (D35).
4. **New crates.** A dependency lands as its own PR through C, with the notices updated.
5. **Record.** A finished stage gets one line in section 8 with its PRs. Nothing else in this ledger changes per stage, except section 5 and section 6 when a row moves.

## 3. Releases, critical path and estimate

Expected release points (D37). A release goes out earlier or later as stages land. Stage day ranges are in section 2.

| Nightly | Day (date) | Expected content | Tracks |
|---|---|---|---|
| N1 | 1 (21 Dec), shipped as `0.1.637-nightly.20261221.2` | The hotfixes, C0, C1, A1–A3 and most of A4, B1–B3, C7–C9, the first parts of C2 and C4. Installed update from 0.1.636 on Windows x64 PASS (Stable data dirs unchanged, D29 holds; Windows arm64 and macOS not covered) | A, B, C, D, E |
| N2 | 1 (21 Dec), failed attempt `0.1.637-nightly.20261221.3` from `75a0863d13` | CI green; release failed on both Windows packages (PE import check rejected `gdiplus.dll`, pulled in by `gpui-component`'s `Input`/`native_menu` via `ColorPicker`). Nothing published, no tag or draft; version slot used up. Fix #2784; PR-time DLL gate #2787 | A, B, C, D, E, F |
| N3 | 1 (21 Dec), failed attempt `next-v0.1.637-nightly.20261221.4` | Publish failed with HTTP 403 on `POST git/refs` (`GITHUB_TOKEN` cannot create a ref at a commit whose `.github/workflows` differs from `main`'s tip). Fix: #2802 (`reserve_next_tag` runs right after validation) | A, B, C, D, E, F |
| N4 | 1 (21 Dec), failed attempt `next-v0.1.637-nightly.20261221.5` (tag `4230f84d5e`) | Publish failed with HTTP 403 on `POST releases` after #2804 and #2806 merged `.github/` changes during packaging. Fix: full freeze through publish, made permanent by #2811 (`f252509661`, two-phase `APP MERGES OK` / `FREEZE OVER` + `--assert-no-live-release-in-flight`) | A, B, C, D, E, F |
| N5 | 1 (21 Dec), shipped as `next-v0.1.637-nightly.20261221.6` from `80dfe67f6f` | Release run `50879958965`: 9 assets with digests, `/api/releases/next` selects it, Stable feeds stay on 0.1.636. Installed update N1→N5 on Windows x64 PASS (D29 Stable dirs hash-identical, Authenticode `NotSigned` per unenrolled policy, `qpdf` edit read-back clean) | A, B, C, D, E, F |
| N6 | 16 (12 Jan) | Open and startup errors (A6); scan-cleanup review (B6) | A, B |
| N7 | 18 (14 Jan) | Final sweep (C10); pen tablet mode (A7) if it is green | C, A |

**First visible parity.** N2 on day 4 shows Stable's colours, dark mode and font, and carries B1's fix for torn pages. N3 on day 7 adds the title bar, tabs and menus. N4 on day 10 completes the visible shell with the toolbar and status bar.

**Critical path.**
- To N3: hotfix 2 merged → C1's library PR (day 3) → C2 chrome (day 7).
- To the end: Track A's serial chain A1 → A2 → A3 → A4 → A5 → A6 (day 15), level with B6, then C10 and N7 (day 18). A7 does not gate N7; if it is late it ships in a later Nightly.

**Estimate.** About 103 worker-days: 24.5 for A, 32.5 for B, 18.5 for C, 13.5 for D (D38) and 14 for E (D39). That is 20 fewer than the 123 before the simplification. Calendar time is about 18 working days, under four weeks, with no allowance for holidays. Re-estimate after C1 and at N4. If C1 falls back to option B (D32), add 3–5 weeks to C2–C5.

## 4. Visual check

UI work from every track is checked against Stable with screenshot pairs. Track C captures each surface in Stable and in Next with the same synthetic fixture and window size, in light and dark, and puts the two side by side. Stable uses the existing `scripts/visual-review` capture. Next uses a window capture on BGK. A surface passes when:
- **Colours.** Every colour comes from a generated token. No colour is hard-coded outside `desktop/src/ui/tokens.rs`.
- **Layout.** Order, grouping, sizes and spacing match the Stable capture. Sizes come from Stable's CSS values.
- **Text.** No text is clipped where Stable shows it in full, checked with the surface's longest label across the nine locales.
- **Theming and icons.** No unthemed region in dark mode. No missing icon.
- **Focus.** A visible focus ring on every focusable control.

## 5. Recorded differences and deferred rows

| Row or surface | Difference | Reason |
|---|---|---|
| V-R02 (fling backdrop) | Not ported | Next paints every page shell each frame (D33). Revisit only if frames show a void |
| V-R18 (jump keeps the old picture) | Covered by B1 | Stable folded its hold into the paper shell (`e0e4d07cbd`). Complete reveal over the shell gives the same result |
| V-I05 (zoom grace) | Next keeps 28 ms | A deliberate tuning (`d47edd83f4`). The migration ledger's 180 ms line is stale. Revisit only if B1 shows abandoned plans |
| D33 bare paper | Stricter than Stable | Stable shows a partial sharp raster when nothing is underneath. Next waits for the complete set |
| PR rows marked "by design" in the report | As reported | D29 keeps Next's profile separate, so Stable's OCR models are not reused |
| PR-P09 (one warm engine child for OCR) | Deferred | Invisible to the user (impact 5) |
| PR-X08 (hide a running Optimize) | Deferred | Polish (impact 5), already acknowledged at M27 |
| W13 (crash reporting with consent) | Deferred until after parity | A new module and dependency with no visible parity effect. D29's identity rule applies when it is built |
| SB-T12, SB-T13, SB-T14 | No work | The report marks them present |
| Physical-hardware rows (trackpad momentum, precision touchpad, pen, spoken screen-reader output) | State tests plus the owner's use of the Nightly | AS4: no such hardware on the lanes |
| C2 nested Mutter (GNOME) frame smoke | Verified on Mutter 50.1 (BGK isolated headless session); Mutter Wayland stays CSD-only | Xwayland `drawn` (`_GTK_FRAME_EXTENTS=[20,20,20,20]`, 20 px CSD shadow alpha 1–38 -> 255, move, resize, double-click max/restore, caption buttons) and `system` (40 px Adwaita SSD, move, resize, double-click max/restore) passed; native Wayland `drawn`/`system` both reached `rest` cleanly (Mutter omits `xdg-decoration`). Temporary `mutter` packages purged afterwards |
| Reader toolbar (Continuous Scroll button) | After Fit Height. With spare room the toolbar keeps Undo and Redo, Back and Forward, both Fit buttons, then Continuous Scroll, in that order. At 22, 34, 36 and 38 em of inner width it guarantees Undo/Redo, Fit, Continuous Scroll and Back/Forward respectively. Four digits are reserved for both the current page and the page count. Only books of 10,000 pages or more need more room. Printed labels and history state never change which buttons fit. When space runs short, Annotate drops its decorative pen before Pages folds into More tools. | Restored in both apps at the owner's request (Next #2959, Stable #2957) |

## 6. Row accounting

Every Partial or Missing row and its owner:

| Report | Rows → stage |
|---|---|
| Viewer | R01 R04 R05 R17 → B1 · R06 R07 R08 → B2 · R11 R12 L03 L06 → B3 · I01 I02 I03 I07 → A1 · T01 T02 T03 X02 → A2 · X01 → C3 · R18 I05 → section 5 |
| Editing | ED-01 ED-11 ED-22 ED-24 ED-26 → C0 · ED-02 ED-03 ED-04 ED-13 → A3 · ED-14 → A3 (ghost), B2 (refill) · ED-06 ED-07 ED-08 ED-09 ED-10 ED-23 ED-32 ED-37 ED-39 → A4 · ED-05 → A7 · ED-12 ED-33 → C3 · ED-30 ED-31 → B4 · ED-36 → B3 · ED-38 → C6 · ED-34 → C9 |
| Processing | S03 S15 PR-P06 → C0 · PR-P07 PR-P08 X03 → B5 · S04 S05 S06 S07 S08 S09 S10 S11 S12 S13 S14 → B6 · PR-P09 X08 → section 5 |
| Sidebar | T1 T2 T3 → C0 · T4 T5 T6 T7 T8 T9 T10 → B4 · T11 → C6 · S3 S4 S5 S6 S9 S13 → A5 · B1 B2 B3 B4 B5 B6 B7 → C7 · X2 X3 L2 L3 L4 → A2 |
| Workspace | W08 W24 W26 W42 → C0 · W25 → C0 (author), C8 (controls, storage), A4, A7, B2, B3, B5 (behaviour) · W16 W17 W20 → C2 · W15 → C3 · W21 W31 W32 → C4 · W44 → C5 · W34 → C6 · W10 → C8 · W38 W39 → C9 · W45 → #2744 (post-baseline) · W04 W05 W11 W12 → A6 · W22 → B2 · W13 → section 5 |

Rows a report marks "different by design" stay as decided unless D30 brings them into scope (ED-37–39, V-X02). The inventory's UI gaps are owned by C1–C9, and by A4, B4, B5 and B6 for their own dialogs and panes.

## 7. Review changes

**First reviews.** The Astra and Neon reviews produced D31, D33 and D35, the `Root` and workspace-discovery check in C1, the wrapper rules and kept `field.rs` in D32, the print, DjVu and update UI, the RTL checks, prefixed row IDs and the row accounting in section 6.

### Second review

Fifteen GPT-6.2 Astra High reviews of `551c4eef8d`. Accepted items were checked against the code where they claim a Next defect. They bind their stage like any other row. The C0 items are folded into the C0 table.

| Stage | Accepted |
|---|---|
| A1 | A flick turns at most one page, but sustained drive keeps turning and fresh contact after momentum turns at once. Held paging steps from the pending target, not the painted page. Linux smooth scrolling is tested with real XI2 events |
| A2 | Named-destination jumps during a coast are tested here, after A1 |
| A3 | Escape removes one layer per press: gesture, selection, then tool |
| A4 | Undo of a FreeText edit restores its original appearance in the saved file. Re-applying an identical highlight is a no-op and keeps Redo. Annotation Select All is document-wide. A new text box keeps the chosen type size in the saved file |
| A5 | A search rerun reuses the stored literal |
| A6 | Stalled launch probes do not block later files. The 64-file cap counts distinct paths (`application.rs:92` counts before removing duplicates). An open that fails after a session restore keeps the file name and Retry |
| B1 | Test a cold shell and a painted base separately. Blank time is measured per visible page. An abandoned DjVu decode is cancelled like a PDF one |
| B4 | Thumbnail overscan and concurrency follow Stable's performance tier (700/420 px normal, 320/120 px low, 1/2/4 renders), with sizes in 32 px buckets |
| B5 | DOCX export has Stable's page scope dialog. Copy Lines keeps untouched lines and their separators. DjVu presets match Stable: recommended Compact sends subsample 2 (`output.rs:218` sends 1), plus compact small, balanced and archival at 4, 2 and 1. The print summary counts selected pages, as Stable. Print and raster-export ranges accept `5-2`, `2..5`, en and em dashes and empty fields. `cores` and `memoryMb` go on job requests only. Save As runs the optimize policy with its setting off, as Stable |
| B6 | Returning to a shown scan preview retires the pending one, so its late failure cannot replace the good preview |
| C1 | `notices.mjs --check FILE`. The font registered under Stable's alias family name. Paper stays white in dark |
| C2 | Right-clicking an inactive tab does not activate it; only the chosen command does. Dragging a tab across panes and onto split edges works by drag, not only by menu; dropping the selected linkable PDF on its own pane edge opens a linked view, an inactive one moves. The system title bar setting chooses the window construction on all three platforms |
| C3 | Toast lifetimes follow Stable: 5 s default, 10 s for failures, persistent notices stay until dismissed (PR-S15 and recovery failures use these) |
| C4 | Save As is enabled for a clean PDF (`shell/commands.rs:361` requires dirty). Menus follow Stable's platform and capability conditions, not a fixed list of eight. Edit > Undo and Redo act on a focused text field before the document. macOS: closing the last window no longer quits (`application.rs:371-375`) |
| C5 | Toolbar includes Undo, Redo, Back and Forward. A failed save stays visible and clickable for retry; Stable's order is saving, failed, then dirty or clean |
| C6 | Dock threshold 548 px. Comments ordered by page, creation time, then source order. W34 covers sidebar, pane splitter and assistant panel widths |
| C7 | Add top-level bookmark appends to the root whatever is selected, also after the last root is deleted (`viewport/bookmarks.rs:288-295` inserts after the selection). A pending rename follows its bookmark when a linked view changes the outline. SB-B1: new bookmarks use the page top, as Stable; following saved mid-page destinations is the gap |
| C9 | Assistant messages are keyed by item, so a second message does not overwrite the first. Each tab keeps its own assistant model choice. Update Skip also works after Download (`application/update.rs:319` admits it only before) |

Declined, one reason each:
- Windows 200% Auto scale witnesses, 4K tile-grid phase and RAM-tier matrices, high-contrast state sheets, semantic token audits: hardening with no observed failure.
- Per-row executable witness lists, extra acceptance lanes and the dependency graph rewrite: stages already require a failing-before test and real input.
- A BGK harness for live update offers and second-release withdrawal semantics: no failing path at the current release cadence; revisit if a withdrawal is ever needed.
- OS quit evidence beyond hotfix 2's real-signal checks and pen barrel-button cases: already in hotfix 2's scope, or the owner's hardware check (rule 4).
- Duplicate window titles in the move-to-window menu: rare, and the list still names distinct windows by order.

### Simplifications

Made on 21 December 2026. The number is worker-days saved; the total is 20.

- **Library gate (2).** It lands on main behind `ui/`: no spike branch, no separate equal-LTO build, no seven-scenario list. Size is read from the Nightly's assets.
- **Harness and lanes (3.5).** Screenshot pairs with existing tools replace the rubric harness; the GNOME lane is one smoke in C2; the event-trace tooling is dropped because the reports already say what each platform delivers.
- **Token drift (1).** A script test in an existing full-checkout lane replaces the new CI job, which makes the accepted sparse-checkout item moot.
- **Verification per D27 (2.5).** A platform-only row is checked once in its stage; the per-row input matrix and per-stage Windows lanes are gone.
- **Rendering acceptance (1.5).** B1 compares with Next before the change on the existing harness, not with a fresh Stable run; the frame check stays.
- **Safety queue (1.5).** One failing-before test per item and one BGK session for the four notices.
- **Visual sweep (3).** Each UI stage checks its own pairs; the rubric lost its 200%, contrast and pixel-difference clauses because the tokens and sizes are Stable's own.
- **Deferred rows (2.5).** PR-P09, PR-X08 and W13 moved to section 5, with V-R18 and V-I05.
- **Present rows and duplicates (0.5).** SB-T12–T14 need no work. Merged: SB-X3 with V-T02, SB-T11 with W34, ED-30 with SB-T8, ED-31 with SB-T9, ED-12 with V-X01, W15 into the toasts, W44 into the surfaces that use it.
- **Library components (0.5).** Settings pages, resizable panels, the Markdown transcript, scrollbars and sliders come from the library (D32).
- **Processing and scan review (3).** One owner for both rails, one scan fixture and one pass.
- **Releases (1.5 more).** Seven half-day Nightlies replace two release stages (D37).
- **Stages regrouped by file owner (0).** The input stage became A1–A3, the sidebar stage was split by pane, and the workspace stage went to A6, B2, C3, C8 and C9. Stage text cites the reports instead of repeating them.
- **Dependencies loosened to interfaces (calendar only).** Tokens, overlays, chrome and the macOS menus no longer wait for each other; rendering no longer waits for the gesture model; editing, processing and scan logic land on the existing row controls and are restyled later.

## 8. Log

Newest last.
- 2026-12-21 · Research · Seven reports at `7c7a15f337`. Hotfixes started for SB-T1–T3 (extended to dialogs), W42/ED-26 and ED-01/ED-11.
- 2026-12-21 · Second review · Fifteen reviews triaged (section 7). Retention and failed-reopen cases sent to hotfix 1. Estimate 123 worker-days.
- 2026-12-21 · Simplified and split into three tracks · Tracks A (Astra), B (Neon) and C (orchestrator) with one owner per mechanism (D35, D36). Rolling Nightlies replace the two releases (D37). Estimate 103 worker-days, about 18 working days.
- 2026-12-21 · A1 · #2660, #2672, #2785 · Navigation stops wheel momentum as soon as the page field opens, a flick turns one fitted page and fresh input cancels a pending search reveal. Nine Stable traces, real XI2 on BGK and injected AppKit phases on hosted macOS. C10 wheel replay matched Stable on X11 and Wayland (120 px per notch, 5.629384× zoom burst) and Windows 11 (100 px, 4.220696×). Track B owns the two rails in #2793.
- 2026-12-21 · A2 · #2680, #2682 · BGK real input copied all 33 rows from pages 1–3 after an edge drag and selected link text. XYZ, FitH, a named destination during scrolling and four page actions landed correctly. Only HTTP, HTTPS and mailto reached the test opener.
- 2026-12-21 · A3 · #2683 · BGK confirmed clean jitter clicks, one drag preview, release outside the page and after scrolling, one Undo, cancellation on deactivation and one Escape per layer. B2 owns the refill after a change.
- 2026-12-21 · A4 · #2686, #2689, #2692, #2694, #2697, #2698, #2701, #2706, #2725, #2727, #2732, #2740 · BGK real input covered note and text editing in Hebrew, Syriac and Arabic, selection, resize, crop, drawing presets and retained styles. qpdf, pypdf and Poppler checked marked pages, appearances, comments, Undo and saved styles. On Windows 11 the locked-file warning offered Save As and the unlocked save succeeded.
- 2026-12-21 · A5 · #2745, #2750, #2753, #2755, #2757, #2758, #2760 · BGK highlighted and revealed all six OCR hits despite offset drift. Linked panes shared one index. Superseding or hiding a query stopped its lookup. Invalid regexes showed a German error before indexing. One Back returned from page 6 to page 1. Rotation kept the third hit, all regex flags and the spaces in a quoted literal.
- 2026-12-21 · A6 · #2711, #2713, #2719, #2721, #2726, #2737 · BGK opened a fifth file past four stalled probes, counted distinct paths, rejected oversized batches in full, showed localized causes and retried a missing file after restore. A forced panic reported the restored tab once. Startup failures showed a dialog on BGK and Windows 11.
- 2026-12-21 · A7 · #2705, #2771, #2776, #2778, #2781, #2788, #2794, #2797 · Tablet mode keeps mouse selection separate from pen drawing and rejects palm input during a stroke. BGK X11 and native Wayland exercised drawing, erasing and Undo. qpdf, pypdf and Poppler checked the saved strokes and page markers. Windows and hosted macOS covered pointer classification. Physical hardware stays with the owner under rule 4.
- 2026-12-21 · A7 follow-up · On Xwayland a stationary synthetic pen leaving proximity sent only raw motion. The hover ring can remain until the next pointer move when no leave is delivered.
- 2026-12-21 · C0 hotfix 1 (`SB-T1`–`SB-T3`) · #2665 (`8094d95612`) · Reopen remaps thumbnail selection via `PageMap`, context-menu and Crop/Print/Export targets bind to originating revision and refuse or remap stale revisions, partial chains past 32 moves are refused, and failed reopens leave generation unchanged.
- 2026-12-21 · C0 hotfix 2 (`W42`, `ED-26`) · #2659 (`89d8e1b6ea`) · OS-initiated termination (macOS `applicationShouldTerminate`, Windows end-session, Linux SIGTERM/SIGHUP) routed through one `application/shutdown.rs` owner that flushes pending checkpoints and crash drafts.
- 2026-12-21 · C0 hotfix 3 (`ED-01`, `ED-11`) · #2661 (`5a1f57d8fc`) · Freehand ink splits cleanly at the exact page-edge crossing instead of clamping or bridging across scroll gaps (`ED-01`); Escape preserves typed note text (`ED-11`).
- 2026-12-21 · C0 safety queue · #2663, #2666, #2667 · All 11 queue rows landed with failing-before tests, W25 `/T` author read back via `qpdf --json` across all 8 saved annotation objects, and all four notices (ED-24, W24, W08, PR-S15) verified in one visible-window BGK session.
- 2026-12-21 · C1 · #2662 (`18360aafcf`) tokens generated from `main.css` with a drift test, and the theme defects; #2670 (`c3612da9cd`) `gpui-component` 1.1.0 behind `ui/`, every workspace window in `Root`, window-wide library keys dropped, library theme and locale from Next's; #2674 (`1baf752f2c`) EVB Noto Sans as five static faces with notice receipts; #2676 sidebar icon asset source and the themed scrim in C's dialogs. BGK real input: light and dark with Stable's tokens and white paper, two windows, a committed tab move and merge, a cancelled quit. CI release builds (LTO off) grew 3.5–5.5 MB with the library and 2.8 MB with the font.
- 2026-12-21 · C1 out of scope · The fixed scrim stays in `viewport/controls/{output,ocr}.rs` (B) and `crop.rs` (A); each is a one-line `.bg(theme.scrim)`.
- 2026-12-21 · C1 out of scope · `theme.warning` now holds `--app-error` for its A, B and D readers, and their hovers still use `theme.selected`; once they move to `theme.error` and `theme.hover`, `warning` goes.
- 2026-12-21 · C1 out of scope · Text fields keep their 20 px FreeText faces; Stable's 14 px input in the UI font belongs to the surface stages.
- 2026-12-21 · C1 out of scope · On BGK Xwayland a window capture can lag the painted state by seconds, mostly while a GPUI tooltip is up, before and after the library (`18360aafcf`); for B to confirm on screen.
- 2026-12-21 · C1 out of scope · A hand edit of `tokens.rs` alone selects only `desktop_native` in CI; the drift test runs when `main.css` or the generator changes.
- 2026-12-21 · C1 out of scope · No macOS window session ran with `Root` (its `accessibilityHitTest:` forwarder is not exercised by tests); the hosted macOS driver can cover it in C2.
- 2026-12-21 · C7 · #2681, #2690 · Bookmarks parity (`SB-B1`–`SB-B7`, §7 Second review): `uniform_list` virtualization, cached rows/page index, saved `pageYRatio` jumps, read-only DjVu outlines (`djvu.rs`), collapse remapping across edits, display-mode icon toolbar, root-append on Add top-level, `BookmarkIdentity` rename retention across external edits, and approved external URI bookmark opening via A2's `selection::external_url` (#2690, handoff 8). Verified via 19 unit tests and a BGK visible-window session (`bookmark-component-ids.djvu` + 400-bookmark `large-outline.pdf`).
- 2026-12-21 · C8 · #2679, #2687 · Storage PR (#2679) added all kept Stable preferences and `AnnotationStyles` with typed `PreferenceEdit` API (handoff 4); Pages PR (#2687) moved Settings into a searchable tab page with section nav chips (removing legacy modal `Panel::Settings`) and added Start page recent search, relative Opened time, per-row Remove without deleting files, and load-error Retry (`W10`, `W25`). Verified via 18 unit/GPUI tests and a two-launch BGK visible-window quit/relaunch persistence session. "Show in folder" on recent rows awaits C5's `shell/reveal.rs`.
- 2026-12-21 · B1 · `8f4aa6fe75`, `e0302372c5` · Complete reveal (D33 / V-R01), directional leading-edge read-ahead (V-R04 / V-R17), engine-side `Cancel` + abandoned-DjVu cancellation (V-R05 / V-R17), and 2-deep tile pipelining (V-R03); wired to A1 `Viewer::motion()`; verified on BGK with 0 torn frames across 116-page CCITT, 21,601-page PDF and 80-page DjVu flings plus G08/G09/M25 gates.
- 2026-12-21 · B2 · #2695 (`2aa8400369`) · RAM-derived memory pool with combined CPU+GPU budgeting and always-admitted visible tiles (V-R06), cross-transition stand-ins across rotation (V-R08), annotation edits (ED-14), and Save/Undo/page-op reopens gated by D33 `PageMap::map` identity (V-R07), and W22 inactive tab cold release/resume wired to Handoff 4 `Settings.active.tab_memory_policy` and `performance_mode`. Verified on BGK with `/dev/uinput` real input (0 blank frames across rotation, annotation edit, save, undo, page delete, page undo; 0 refused/missing tiles on 4K + linked split pane under `--memory-mib 2048`; exact page 4 / zoom 2.065 cold-tab resume), G08 `--view-check`, G09 (`growthPercent: 0.44%`, `retainedCycles: []`), and M01 (P02 peak 141.0 / settled 107.2 MiB, P04 peak 155.6 / settled 136.0 MiB, 0 ms blank-only).
- 2026-12-21 · C9 · #2696 · Assistant (`W38`, `W39`, §7 Second review): item-keyed messages (`item_id` + `finalized`, sealed across tool calls), per-tab model choice (`tab_choices`), persisted model choices and favorites (`<profile>/assistant/preferences.json`, D29), Favorites-first picker with star toggle, per-message/code-block Copy, structured Meanwhile Markdown renderer, live tool activity badge + history trail. Updates: `Defer` and `Skip` admitted before and after Download (`State::Available | State::Ready`) + progress bar in `Panel::Updates`. Whiteboard (`ED-34`): blank A4 portrait PDF under `<profile>/Whiteboards/`, wired to C4's `NewWhiteboard` menu/`Cmd/Ctrl+Shift+B` command and Start page, opens in right split pane beside active document, arms Draw tool, auto-saves on close without prompting. Verified via 19 unit/GPUI tests and a BGK visible-window session (`sample.pdf` + right-pane whiteboard + assistant picker/favorites persistence). Out of scope: `ui/` Markdown/Dialog wrapper swap (Meanwhile rule).
- 2026-12-21 · B3 · #2714 (`d32ae7bcf9`) · Large-document provisional page-size streaming (V-R11), O(1) cached `LayoutCache` with `Arc<Geometry>` reuse (V-R12), committed `resize_anchor` across resize bursts near document end (L03), lower-median width equalization `[1/8, 8]` wired live to Settings `equalizePageWidths` and `defaultViewMode` (L06, W25), and bounded background annotation scan (`<= 2,000` pages / `<= 10,000` records) with incomplete-inventory banner in Annotations tab (ED-36). Verified via 52 unit/GPUI tests and BGK real-input session: 21,601-page PDF first painted at 334.4 ms before `page-sizes-complete` (763.0 ms) and `annotations-read` (965.2 ms) with `omissions: ["page-cap"]`; at-rest `prepareMs` 0.053 ms on 21,601 pages vs 0.052 ms on 116 pages; resize burst near document end clamped 175 px and returned with 0.00 px drift; mixed-size pages equalized from 2.00x ratio to 0 px width delta; G08 `--view-check` (5/5 kills), G09 (`growthPercent: 0.23%`, `retainedCycles: []`), and M01 (P02 159.7/130.5 MiB, P04 159.1/158.3 MiB, 0 ms blank-only; P05 slowest jump 81 ms) green.
- 2026-12-21 · N1 · `next-v0.1.637-nightly.20261221.2` from `23e67a245a` (CI 50809985465, release 50814806743) · Nine assets. `/api/releases/next` selects it, and GitHub Latest and the three Stable feeds stay at 0.1.636. The merge freeze lasted about 35 minutes and ended at validation. Installed update from 0.1.636 on Windows x64 PASS; Stable's data directories were unchanged, so D29 holds (Windows arm64 and macOS not covered).
- 2026-12-21 · D40 · Track F (Neon) replaces the C2 Opus worker. B6 moves to Track D. The Mac and Kubuntu join placement.
- 2026-12-21 · B4 · #2735 (`517613bcfa`) · Separate thumbnail render lane with tier-scaled concurrency (`1/2/4`), 32 px raster width buckets, larger-bucket reuse, 3-attempt failure cap with retry pill, and 30 s timeout (SB-T4, §7); O(1) virtualized rail with tier overscan (`700/420 px` normal, `320/120 px` low) and distance-ordered demand (SB-T5); auto-follow with 16–48 px comfort inset, centring on distant jumps, 700 ms manual cooldown, and A1 `Viewer::motion()` gating (SB-T6); non-blanking thumbnail stand-ins across edits/reopens via `PageMap::map` (SB-T7); right-edge rail scrollbar and 40 px edge auto-scroll (6 px/16 ms) + wheel drop-slot update during reorder drags (SB-T8, ED-30); `Ctrl/Cmd+A` Select All, `Escape` clear, Pages pane selection bar, per-row checkboxes, page numbers/labels, and external file drop at hovered slot (SB-T9, SB-T10, ED-31). Verified via 628/628 desktop unit/GPUI tests and BGK real-input session: 21,601-page rail fling (`2700 px` -> `0 px`, `missing: 0`, `extraRequestsOnReturn: 0`, `thumbnailInFlight: 4`, `thumbnailOverscan: [700, 420]`), checkbox selection, `Ctrl+A` 12/12 selection, edge auto-scroll reorder past initially visible pages (`railScroll: 441 px`, `reopenedMissing: 0`, `pdftotext` readback confirmed `B4OPS_MARKER_1` moved to page 3), G08 `--view-check` (5/5 kills, 2.62–4.16 ms), G09 (`growthPercent: 0.34%`, `retainedCycles: []`), and M01 (P02 150.3/114.0 MiB, P04 152.1/152.1 MiB, 0 ms blank-only; P05 slowest jump 89 ms). Out of scope: `ui/` checkbox/context-menu wrapper restyle (Meanwhile rule, Handoff 2).
- 2026-12-21 · C4 · #2693, #2699, #2708, #2720, #2733 · Unified all Appendix A and W32 shortcuts onto GPUI actions and `commands::bind_keys` (removing hand-matched dispatch), text-field-first Edit (`field::*`), clean-PDF `Save As`, W21 macOS keep-alive on last window close, capability-driven native menus (`shell/menus.rs`) with M24 one-live-menu-set equality and `TabCommand::gpui_action` routing, layout-aware physical key-equivalent rebinding on keyboard layout change (`APP_BINDINGS_META` + `on_keyboard_layout_change`), and Windows/Linux in-window menu bar wired into Track F's `chrome::menu_bar_slot` (`ui/menu_bar.rs`: mouse/hover/`F10`/bare `Alt`/arrows/`Escape`, scrollable dropdowns below the title row, compact menu fallback below 960 px). Verified via unit/GPUI menu-action equivalence tests, 5/5 Russian-layout shortcut checks on BGK X11 (`/dev/uinput` under `setxkbmap ru`) and `bgk-win11` (`HKL=0x0419`), hosted macOS `gpui-m24` acceptance (`50815550267` green), and BGK X11 + `bgk-win11` (`50824742462`) in-window menu bar checks (`F10`, bare `Alt`, `zoom` dispatch, clear of caption buttons and drag area).
- 2026-12-21 · C5 · `295cc42ee1`, #2715 (`0bfecc936c`), #2746 (`bfc12d0c7a`) · Added `shell/reveal.rs` (W44 Show in Folder) wired into status bar, tab menu, and export notices; Stable 1.9 rem status bar (`viewport/controls/status_bar.rs`) with update version pill and failed-save clickable retry in Stable's order (`Saving -> Failed -> Dirty -> Clean`); Stable 3-section 47 px toolbar (`viewport/controls/view.rs`: Save split button with retry tint, Undo/Redo, Back/Forward, segmented Page & Zoom groups, inline Fit Width/Height, Hand/Text Select/Quick Note, `Annotate ▾`, `Scan & OCR ▾`, responsive collapse, persistent More `⋯`, and Handoff 10 `Equalize page widths` toggle in Zoom & View menus). Verified via unit/GPUI tests, `notices.test.mjs`, BGK X11 real `/dev/uinput` toolbar clicks (`toggle-sidebar`, `next-page`, `previous-page`, `zoom`, `zoom-out`, `fit-height`, `fit-width`), and BGK settled visual captures at 520 px, 1280 px, and 1920 px in Light and Dark modes.
- 2026-12-21 · C6 · #2718 (Handoff 12), #2742 (Handoff 11), polish · Moved Search into its own `Panel::Search` sidebar tab (`sidebar-search`, preserving `search-case`/`search-word`/`search-regex`/`search-next`/`search-previous`, handed off to Track A); built Stable's `AppSidebarShell` (4-icon tab bar + panel header with live count), 548 px dock vs overlay+scrim threshold, W34 persisted `sidebarWidth` (`220..=520`, default `272`) and `assistantWidth` (`240..=560`, default `384`) with drag-end persistence and keyboard-resizable sashes + pane splitters (`divider-{id}`), ED-38 Annotations pane (page -> creation time -> source order, formatted timestamps, shape style preview, `StyledText` search-match highlights, preserved `ListState` scroll across edits), and collapsible `Number Pages` footer in `Panel::Pages`. Verified via 26 unit/GPUI tests and BGK X11 real-input captures (sash drag persisting `sidebarWidth: 392.0` across relaunch, overlay+scrim at 500 px `< 548 px`, expanded Number Pages footer, and synthetic RTL Hebrew/Arabic/Syriac annotations fixture).
- 2026-12-21 · C2 · #2684 (W20 window titles and hosted-macOS `Window.swift` lookup), #2685 (W17 tab menu and Move Tab to New Window), #2691 (W16 tab drag across panes and onto split edges), #2703 (`0e25bcfaff`, drawn title row, `systemTitleBar` choice on all three platforms, duplicate `WindowBorder` removal and persisted `DragState` fixing the Linux X11 title-row drag defect), #2709 (`5436c3d9ad`, GPUI #4598 Windows caption button hit-testing in `vendor/gpui_platform_windows`), #2723 (`41bdd1d54c`, Track E C4 in-window menu bar slot `chrome::MenuBarSlot` / `chrome::menu_bar_slot` in `caption_overlays` and `Frame::reserve`). Verified: BGK real-input (`marked-two-page.pdf`) passed move, tab-drag non-move, resize, double-click maximize/restore, caption buttons and KWin window/app menus on both X11 and KDE Wayland in both `drawn` and `system` title-bar settings; `bgk-win11` interactive run on CI exe (`50816787960`, `717cc948cc`) confirmed `WM_NCHITTEST` (`HTCLOSE=20`, `HTMAXBUTTON=9`, `HTMINBUTTON=8`, `HTTOP=12`, `HTCAPTION=2`) and real `SendInput` drag, double-click maximize/restore, corner + top-edge resize and top-band caption clicks; hosted macOS `gpui-m10` run `50813420287` (`17ae8b21d4`) passed with `Window.swift` process+layer lookup and captured the transparent title row with traffic lights; `1440×900` light and dark screenshot pairs (`saved-rtl-ocr.pdf`) matched Stable. Follow-ups (out of reach in C2): title-row split-view popover (awaits C3 popover) and end-of-title-row sidebar toggle (awaits Track E sidebar). Nested Mutter (GNOME) smoke recorded in section 5.
- 2026-12-21 · B5 · #2747 (`2eb2408872`) · 30 min job inactivity timeout killing stalled `evb-engine run` children while progress resets the timer (PR-P07); per-job `cores` and `memoryMb` resource budgets from live host availability divided by concurrent jobs sent on `evb-engine run` requests only (PR-P08, §7); omitted-annotation print warnings remapped from subset indices back to original physical page numbers and surfaced in `Panel::PrintConfirm` (PR-X03); Print dialog parity at 576 px max width with 2:1 Layout/Orientation grid sized for Dutch/Russian labels, active view mode start, live selected-page summary, `5-2`/`2..5`/en-em-dash/empty range parsing, and system dialog hint; DjVu view-only banner with Convert to PDF trigger, `DjvuConvertDialog` with file/page/DPI metadata, Stable's 6 presets (`compact-djvu-aware` subsamples 4/2/1 with Recommended at subsample 2 fixing `output.rs:218`, plus collapsible Advanced direct raster presets 1/2/4), Preserve Bookmarks toggle, conversion progress bar, and Retry on failure; DOCX page-scope dialog and `docx::Request.pages` filtering (§7); Copy Lines paragraph alignment preserving untouched line breaks and separators (§7); W25 Save As lossless optimization wired to `Settings.active.optimize_pdf_on_save_as` (running on non-Low hosts >= 64 MiB even when off, skipping signed/encrypted/XFA/PDF-A, keeping only strictly smaller verified outputs); `theme.scrim` in `output.rs` and `ocr.rs`. Verified via full desktop test suite (672/672 including 34/34 OCR tests), BGK `/dev/uinput` real-input captures (EN Print, Dutch Print with zero clipping on `Tegenoverliggend met eerste pagina los`, DOCX scope, DjVu banner, and DjVu Convert dialog), and independent `qpdf --check` + `pdfinfo` readbacks of DjVu-to-PDF (`compact-djvu-aware`, subsample 2, 2 pages, 0 errors), print layout (`facing-first-single landscape` on 5-page subset -> 3 landscape A4 sheets, 0 errors), and Save As lossless rewrite (`7778 -> 7733` bytes, 0 errors). Out of scope: `ui/` dialog wrapper swap for OCR/Optimize/Output (Meanwhile rule, Handoff 2 — C3 dialog wrapper not yet on main).
- 2026-12-21 · B6 · #2704 (`4a07daeabf`, PR-S04..S06 workflow: queued runs during detection, findings/matched-size review & 1-click answers, multi-page selection/scoped bulk edits & sparse per-edit delta undo), #2707 (`d7c9a49713`, PR-S09..S11 per-page controls: auto-dewarp & depth 0.5–4.0, ±15° manual skew, per-page margins & 3×3 placement drag/nudge), #2722 (`43771a7640`, PR-S07..S08 overlays: draggable spread cutter `manualSplit` and manual picture/fill zone editor), #2729 (`972cd275e6`, PR-S12..S13 & §7 B6: split raw/cleaned preview stages, bounded raw & preview LRU caches, in-flight retirement on return to shown/cached preview, preview zoom 100%–400% with pan & debounced high-DPI detail tiles), #2748 (`3871738ff7`, PR-S14: virtualized scan-cleanup thumbnail rail reusing B4's thumbnail render lane/policies, per-page detection & cleanup run status, quick exclude/include switch, Needs review filter and honest counts); plus C8 follow-up #2730 (`ab91e0f4c0`, "Show in Folder" on Start-page recent rows via `shell/reveal.rs`). Verified via 45/45 scan unit tests, live `evb-engine` scan-cleanup & witness oracles (`e143`–`e149`, tonal plate preservation, hidden text & navigation survival, unsaved store output), and BGK real-input session on a synthetic 3-page scan (`3 source pages`, rail exclude/restore, dewarp depth, 150%/Fit zoom, 0-rerender cache hit on return, and cleaned selection output opening). Out of scope: Assistant Markdown & `Panel::Updates` swap awaits C3 dialog/Markdown wrappers.
- 2026-12-21 · C3 menus, tooltips and dialogs · #2736 (`9bf5178938`), #2749 (`c0f08d2b7c`) · `ui::Menu<T>` anchored menus on the library popup menu (application menu from C4's menu bar menus, tab menu W17, Stable's page menu with T1 targets, C5's toolbar dropdowns), `ui::tooltip` with the muted shortcut, `ui::Dialog` (Stable's AppModal) for the Close question, Clear Recent, Go to Page, the password and unprotected-save questions, Number Pages, Combine and the Updates and print list frames; the library's chevrons and checks draw Phosphor. No command list is a modal. BGK real input (uinput, KWin captures) and AT-SPI roles and names, light and dark: 26 checks; the AT-SPI bus was repaired by restarting the user unit `at-spi-dbus-bus.service`. Toasts and the colour picker moved to Track D, context menus (canvas point menu, outline menu, closing on a page-set change) to Track E; `Panel` and `Sheet` stay until OCR, Output, Crop and Optimize move.
- 2026-12-21 · C3 context menus (`V-X01`, `ED-12`) · #2754 (`cf609c3923`), #2777 (`4e427a32bf`) · Canvas point context menu (`viewport/context_menu.rs`, capturing `Viewer::point_hit` at open) and outline context menu (gated on Edit Mode in #2777), closing on page-set changes.
- 2026-12-21 · C3 toasts (`W15`) · #2764 (`cf6bcd8e83`) · Per-window `ui::toast` stack routed from `workspace/window.rs` and `viewport` with Stable lifetimes (5 s default, 10 s errors, persistent for W08/PR-S15), Dismiss all, details, Copy, Retry actions, ED-24 forget-on-dismiss, and `ui::ColorPicker` dead-code removal; verified on BGK in light and dark.
- 2026-12-21 · W45 · #2744 (`34b21283e8`) · Fixed update restart refusal while clean or cold documents or the Settings tab are open (`Viewer::can_restart`), keeping busy-state refusals.
- 2026-12-25 · W45 · The update restart keeps unsaved work without a question: it writes the drafts, settings and window checkpoints first, and the next start opens the same tabs, still unsaved. Only a document whose draft did not reach the disk asks (Save, Don't Save, Cancel). A changed whiteboard is no longer saved to its file by the restart; its changes come back unsaved like any other. A failed settings or checkpoint write refuses, and busy states refuse as before. Settings, Combine and Task Manager tabs are left out of the session record, so they no longer come back as Start tabs.
- 2026-12-21 · Follow-ups · #2751 (`cf242f9752`) `ui::ColorPicker` wired into `viewport/styles.rs`.
- 2026-12-21 · Follow-ups · #2752 (`fdb1577728`), #2774 (`4bdb654d93`) B4 thumbnail rail live C6 sash resize without bucket thrashing and post-fling auto-follow settle wakeup.
- 2026-12-21 · Follow-ups · #2756 (`8627824219`), #2775 (`1486f9f40e`) CI `DESKTOP_FOCUS` shortcut (D41) and desktop-fast main / platform-neutral PR lanes (D45).
- 2026-12-21 · Follow-ups · #2759 (`fb810442f1`) B4/B5 OCR, Output and Optimize dialogs moved to `ui::Dialog` and thumbnail rail restyled onto `ui/`.
- 2026-12-21 · Follow-ups · #2762 (`91724e7bf8`) C2 title-row split-view menu and sidebar toggle.
- 2026-12-21 · Follow-ups · #2765 (`20b7f65459`) Combine moved to `ui::Dialog`, `Sheet` deleted, and `ui::Menu` row height, icon token and dark-mode fixes.
- 2026-12-21 · Follow-ups · #2766 (`810e801812`) `desktop/src/ui/README.md` design-system layer conventions (D42).
- 2026-12-21 · Follow-ups · #2767 (`75a0863d13`) C3 `ui::markdown` wrapper (`selection::external_url` link filter, token colours, per-block Copy) and Assistant transcript swap.
- 2026-12-21 · Follow-ups · #2768 (`856214674b`) A4 Crop review dialog moved onto the shared `ui::Dialog` header and footer.
- 2026-12-21 · Follow-ups · #2777 (`4e427a32bf`) C10 Track E visual parity fixes for C4–C6/`ui/` and Edit-Mode gate on the outline context menu.
- 2026-12-21 · Follow-ups · #2780 (`852858f715`) C10 Track D nine-locale clipping fixes (scan-cleanup rail/row wrap and short-viewport Start page scroll).
- 2026-12-21 · Follow-ups · #2782 (`d04c97dd62`) C4 macOS native menu bar rebuild on window activation, load, open, restore and tab switch.
- 2026-12-21 · N2 attempt · `0.1.637-nightly.20261221.3` from `75a0863d13` · CI green; release failed on both Windows packages because the PE import check rejected `gdiplus.dll` (pulled in by `gpui-component`'s `Input`/`native_menu` via `ColorPicker`). Nothing published, no tag or draft exists, and the version slot is used up. Fix is #2784; PR-time DLL gate is #2787.
- 2026-12-21 · D41–D47 · Recorded decisions D41–D47 and post-programme simplification backlog.
- 2026-12-21 · Track F follow-ups (C2/C10) · #2762 (`91724e7bf8`, split-view popover on `ui::Menu` + end-of-title-row sidebar toggle), #2786 (`e0b2820b5e`, square 28×28 title-row split/sidebar icon buttons matching Stable), #2792 (`3a0cc0ae7d`, assistant-width-aware right-end title-row reserve fixing DE/FR/RU menu-bar overlap + 480×320 logical `MIN_WINDOW_SIZE` and X11 HiDPI `WM_SIZE_HINTS` scaling in `vendor/gpui_platform_linux`). Verified: isolated GNOME Mutter 50.1 smoke on BGK (section 5) and hosted macOS `gpui-c10` light/dark Next vs Stable sweep (`50853015355`, `1024×684`, `marked-two-page.pdf`, 22 captures across title row, toolbar, status bar, sidebar, Split View menu, Print dialog, Settings, and native AX menu bar).
- 2026-12-21 · N3 attempt · `next-v0.1.637-nightly.20261221.4` · Failed at publish with HTTP 403 on `POST git/refs`: `GITHUB_TOKEN` cannot create a ref at a commit whose `.github/workflows` differs from `main`'s tip. Fixed in #2802 (`4230f84d5e`), moving `reserve_next_tag` right after validation.
- 2026-12-21 · N4 attempt · `next-v0.1.637-nightly.20261221.5` (tag `4230f84d5e`) · Failed at publish with HTTP 403 on `POST releases` after #2804 and #2806 merged `.github/` changes during packaging. Fixed by holding a full freeze through publish, made permanent in #2811 (`f252509661`, two-phase `APP MERGES OK` / `FREEZE OVER` plus `--assert-no-live-release-in-flight`). D46 rule landed in `AGENTS.md` and `docs/release-channels.md`.
- 2026-12-21 · N5 · `next-v0.1.637-nightly.20261221.6` from `80dfe67f6f` (release run `50879958965`) · Published 9 assets with verified digests; `/api/releases/next` selects it and Stable feeds stay on 0.1.636. Leg times: Linux x64 16m49s, Linux arm64 17m15s, Win x64 24m37s, Win arm64 24m54s, macOS 26m54s (cold), publish 56s.
- 2026-12-21 · N1→N5 installed-update check (Windows x64) · PASS · Installed published N1 (`0.1.637-nightly.20261221.2`) into a clean Next state, set dark mode via real input, checked Settings → Updates, downloaded and installed N5 (`0.1.637-nightly.20261221.6`), and confirmed automatic relaunch as `0.1.637-nightly.20261221.6` with Next's profile and dark theme preserved. Authenticode `Status=NotSigned` matches the unenrolled Windows publisher policy (verified by GitHub asset digest and feed SHA-512). All Stable data directories remained SHA-256 hash-identical (D29) with no Electron profile written. Opened a public fixture PDF, saved a sticky-note edit (`N5_UPDATE_SMOKE`, author `/T`), and verified 0 errors via `qpdf --check` and `qpdf --json` read-back. Full uninstall and scratch cleanup verified afterwards.
- 2026-12-22 · C10 · Linux AT-SPI reports Print as enabled for an invalid range (#2824). `accesskit_atspi_common` 0.19.1 (`src/node.rs:373–377`) checks disabled state only for roles supporting read-only, which excludes buttons in `accesskit_consumer` 0.38.0 (`src/node.rs:844–862`). [The upstream fix](https://github.com/AccessKit/accesskit/commit/6ee0558b6315b3ef1594db24ce45a030ecac7cb5) first shipped in 0.21.0 and requires AccessKit 0.25, outside GPUI 0.3.0’s 0.24 range.
  A standalone Button reproduced the error in `accesskit_atspi_common` 0.19.1 without GPUI or D-Bus. In both BGK themes, GPUI marked Print disabled and removed Click for page 9 of 2, but AT-SPI still reported Enabled and Sensitive.
- 2026-12-22 · Track B follow-ups (B3/B4/D44) · #2783 (Fit Width single-page / equalized rule & indicator), #2793 (PDF and scan thumbnail rail wheel normalization via `wheel::pixel_delta`, 120 px/notch matching Stable), #2790/#2798/#2800/#2801/#2807 (D44 scrollbar page bubble, cached thumbnail stand-ins, fast-motion low-res preview tier, faint unloaded page number, and bounded idle SHA-256 preview cache), #2813 (B4 compact inline Pages rail rows, `"N pages"` header count, and prepaint animation-frame wakeup).
- 2026-12-22 · N5 Track B performance baseline vs N1 · Published N5 (`next-v0.1.637-nightly.20261221.6`, `80dfe67f6f`) vs N1 (`next-v0.1.637-nightly.20261221.2`, `23e67a245a`) on BGK X11 (release `.deb` artifacts, no `--fast`). G08 `--view-check`: PASS (5/5 kills, `killToGoneMs` 1.84–3.04 vs 2.00–3.67 ms, `killToNextTileMs` 22.00–23.90 vs 19.87–31.56 ms, `closeMs` 3.23 vs 2.16 ms). G09: `g09-cycles` PASS (`0.22%` vs `0.28%`, 0 retained), `g09-reader-teardown` PASS (`0.51%` vs `0.28%`, 0 retained), `g09-teardown` `-1.72%` vs `-1.77%` (0 retained; see warmup note below). M01 (3 warm + 1 warmup): P02 signal `227` vs `251 ms` (−9.6%), peak `196.7` vs `177.7 MiB`, settled `146.7` vs `145.3 MiB`, blank/stale `46` vs `63 ms` (−27.0%), blank-only `0` vs `0 ms`; P04 signal `251` vs `241 ms`, peak `184.4` vs `194.4 MiB` (−5.1%), settled `175.6` vs `174.3 MiB`, blank/stale `90` vs `111 ms` (−18.9%), blank-only `0` vs `0 ms`; P05 signal `296` vs `268 ms`, peak `196.7` vs `192.9 MiB`, settled `170.3` vs `174.0 MiB` (−2.1%), blank/stale `72` vs `72 ms`, slowest jump `90` vs `88 ms`. M25/G01 installers (`<= 50 MB`): Win x64 `.exe` `32.81` vs `31.34 MB` (+4.7%, PASS), Linux amd64 `.deb` `33.36` vs `31.98 MB` (+4.3%), macOS arm64 `.dmg` `37.72` vs `35.99 MB` (+4.8%); all non-page-match M25 checks PASS. D44 240% fast-scroll (2,280-page 300-DPI JPEG scan, `2.565×`, `/dev/uinput`): N1 `first_non_blank` `120.2 ms` (`97.4 ms` blank), `sharp_rest` `111.7 ms`, peak/settled `287.05 / 271.66 MiB`; N5 cold (Item 3) `59.6 ms` (−50.4%, 2.02×), blank `27.9 ms` (−71.4%), `sharp_rest` `102.0 ms`, `262.35 / 261.30 MiB`; N5 warmed (Item 4) `25.2 ms` (−79.0%, 4.77×, ~0 blank frames), `sharp_rest` `80.0 ms`, `257.57 / 257.57 MiB`.
- 2026-12-22 · N5 baseline gate root causes (harness, non-product) · #2820 (`c8489e1872`), #2821 · (1) M01/M25 Linux `page-match` FAIL: KWin composited `spectacle` capture on BGK confirmed N5's 20 logical px CSD shadow (`_GTK_FRAME_EXTENTS = 40,40,40,40` at 2×) is properly transparent (not a product defect; only uncomposited X11 `import -window` read alpha=0 as black). `kwinCapture()` in `scripts/diagnostics/desktopBaselineNativeCapture.ts` resized CSD windows (`frameGeometry` set to larger `clientGeometry`, growing `1000×800` → `1040×840` after frame capture) and cropped from hardcoded `KWIN_ORIGIN` `(80, 80)` instead of KWin `bufferGeometry` `(40, 40)`. Fixed in #2820 without loosening `pageCaptureMatch` thresholds; published N5 rerun PASS with `0` `pageMatchFailures` on `m01-native-smoke` (`P01` 164 ms / 99.1 MiB, `P02` 221 ms / 54 ms / 0 ms blank-only / 150.3 MiB, `P04` 269 ms / 113 ms / 0 ms / 177.3 MiB, `P05` 327 ms / 73 ms / jump 87 ms / 191.5 MiB) and 3× warm M01 (`P02` 262 ms / 55 ms / 0 ms / 149.1 MiB, `P04` 262 ms / 109 ms / 0 ms / 177.5 MiB, `P05` 332 ms / 72 ms / jump 82 ms / 197.8 MiB). (2) `g09-teardown` `keptFraction = 0.636` FAIL (N1 and N5, and never green on X11 since M07 `99.6%`): M25 `LD_PRELOAD` attribution (`docs/gpui-migration.md`) and an 11-cycle published N5 `--teardown-check` + `/proc/<pid>/smaps` trace (`idle` 102.45 MB → `closed_1` 102.52 MB → `closed_2` 106.60 MB as glibc `M_MMAP_THRESHOLD` adjusted upward → `closed_3..11` 105.67–105.81 MB; `[heap]` byte-identical `13,725,696 B` from `closed_6` to `closed_11`; `drm/memfd` byte-identical `12,288 B`; cycle 10/11 freed `99.5%`/`99.6%` of open delta; `growthPercent = +0.082%`) confirmed one-time RADV LLVM `PassRegistry` + glibc arena warmup with zero EVB retention. #2821 aligns `keptFraction` with `cycleGrowth()`'s post-warmup medians (`median(cycles 8–10)` over `median(cycles 2–4)`), adds a fixed `16 MiB` cap on one-time `warmupDeltaBytes` (`TEARDOWN_WARMUP_MAX_BYTES`, ~2× the largest legitimate warmup across Linux X11 `8.07–8.2 MiB`, Wayland `3.9 MiB`, and Windows `<= 0`; hosted macOS virtual-GPU growth is already caught by `grew`) so large flat cycle-1 retention is still flagged, and preserves the `0.5` `keptFraction`, `10%` growth, and `0`-retained-leases bounds; published N5 BGK samples all PASS (`g09-teardown`: `warmupDelta +8.07 MiB <= 16 MiB`, `growthPercent -1.75%`, `keptFraction -0.808`, `investigate false`; `g09-reader-teardown`: `warmupDelta +1.08 MiB <= 16 MiB`, `growthPercent +0.33%`, `keptFraction 0.014`, `retainedPoolCycles []`, `investigate false`).
- 2026-12-22 · No layout shift: an invalid hex field, a selected `ui::select` option, the Combine drag outline and Combine's pending-result buttons keep constant border and check room.
