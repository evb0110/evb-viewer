# EVB Viewer Next vs Stable: UI parity inventory

Source: `origin/main` 7c7a15f337, read-only code inspection on the Mac. No app window was opened. Paths are relative to the repository root. Next lines are `desktop/src/...`, Stable lines are `app/...` or `electron/...`.

Stable has no Nuxt UI or Tailwind (removed in PR #2391). Its only headless dependency is `reka-ui` 2.10.4 (`package.json:176`), wrapped by in-house components. All design tokens are CSS custom properties in `app/assets/css/main.css`.

## 0. Key findings

| # | Finding | Evidence |
|---|---|---|
| 1 | Next has no component layer. Every button, row, dialog and tab is an inline `div()` chain repeated per file, with one shared focus-ring trait. | `shell/theme.rs:7-32` is the only shared control code. `Role::Button` is hand-built in 17 files |
| 2 | Every menu, the Settings page, Open Recent, print confirm, close confirm and the right-click and tab context menus are one centered modal list of `(label, value)` rows (`Panel` + `overlay`). Next has no anchored popover, dropdown or context menu. | `viewport/controls.rs:36-70`, `viewport/controls/view.rs:786-1218`. No `anchored()` or `deferred()` call exists anywhere in `desktop/src` |
| 3 | The macOS menu bar has exactly the product, File, Edit, View and Window menus, because `shell::menus` builds only those. Pages, Annotate, Scan & OCR and Help were never ported. Quit sits in Window, and the app menu has no About, Services, Hide or Quit. | `shell/mod.rs:39-88`, `workspace/actions.rs:106-128`, compare `electron/menu.ts:935-955` |
| 4 | Native menu items show no shortcuts. GPUI takes key equivalents from keymap bindings (`vendor/gpui_platform_macos/src/platform.rs:425`), but Next parses shortcuts by hand in `Action::shortcut` and binds only text-field and assistant contexts. | `shell/commands.rs:425-500`, `field.rs:84-126`, `assistant/panel.rs:68-81` |
| 5 | The window uses the default system title bar (`appears_transparent: false`) on every OS. The tab strip is a separate 32 px row inside each pane. | `workspace/window.rs:185-200`, `:56`, `:1336-1347` |
| 6 | Theme is 9 colours keyed on one `dark: bool`. 12 of 18 light/dark values match Stable exactly. The light page canvas, the selected/hover fill and the warning colour differ. Error, info, success, tab-bar, muted, elevated, accent-soft and scrim tokens are missing. | `shell/theme.rs:34-62`, section 2.5 |
| 7 | Text fields ignore the theme and UI scale: white box, `#8a8a8a` border, `#1f1f1f` text, red `#d0021b` caret, 20 px text on a 30 px line, everywhere (search, page entry, notes, assistant). | `field.rs:50-51`, `:1149-1153`, `:1204`, `:1494` |
| 8 | Sidebar tab icons call `svg().path("ph:file")`, but the app registers no `AssetSource` (`application.rs:330`), so the icons most likely paint nothing. The toolbar uses `svg().data(icons::svg(..))` and works. | `viewport/comments.rs:503` |
| 9 | Next has no status bar, no toast stack, no dropdown button and no resizable sidebar or assistant (fixed 200 px and 384 px). Only the pane split has a 4 px sash. | `viewport/tab.rs:31`, `assistant/panel.rs:31`, `workspace/window.rs:1596-1608` |
| 10 | Ledger D26 (`docs/gpui-migration.md:138`) says Next's look "may differ" and needs no style parity. The owner's new request reverses that. D26 and D16 (`:101`) need an owner-recorded revision before parity work is gated on it. | `docs/gpui-migration.md:101`, `:138` |

## 1. How Next's UI is built today

### 1.1 Theme and tokens

| Aspect | Today | Cite |
|---|---|---|
| Token struct | `Theme { chrome, canvas, overlay, text, muted, border, primary, selected, warning }` | `shell/theme.rs:34-45` |
| Construction | `Theme::new(dark)` picks a light or dark hex per field. It is rebuilt in every `render` from `cx.global::<Settings>().active.dark` | `shell/theme.rs:47-61`, e.g. `viewport.rs:2259` |
| Modes | Light and dark only. There is no system mode and no `observe_window_appearance`. That matches Stable, whose setting also has only light and dark | `shell/settings.rs:61`, `packages/contracts/settings.ts:155-157` |
| Scale | One `scale()` factor (auto 1.0, compact 0.9, default 1.0, comfortable 1.1, large 1.25) multiplies selected px literals by hand. Stable's preset factors are the same. Next's auto is 1.0 on every OS; Stable's auto compensates Windows OS scale | `shell/settings.rs:30-36`, `app/composables/useUiScale.ts:14-40` |
| Spacing, radii, type | GPUI Tailwind-like helpers (`px_2`, `gap_1`, `rounded_md`, `text_sm`) plus literals (`TOOLBAR = 40`, `TAB_STRIP = 32`, `SIDEBAR = 200`, buttons 30 px, icons 19 px, toolbar text 14 px, tab text 13 px). There are no spacing, radius or type tokens | `viewport.rs:75`, `workspace/window.rs:56`, `viewport/tab.rs:31`, `viewport/controls/view.rs:95-96,142,189` |
| Font | GPUI default `.SystemUIFont` (SF on macOS). Stable uses `EVB Noto Sans`. Only FreeText fonts (DejaVu, Noto Hebrew, Noto Syriac) are embedded | gpui-0.3.0 `style.rs:490`, `field.rs:53-66` |
| Hard-coded colours | 31 literal `rgb`/`rgba`/`hsla` values outside the theme: the modal scrim `rgba(0x141c254f)` (same in both modes, 8 files), white page and thumbnail fill, text field colours, zoom-area tint, annotation selection | `viewport/controls/view.rs:1197`, `sheet.rs:127`, `field.rs:1152-1204`, `viewport.rs:2515-2546`, `viewport/thumbnails.rs:409` |

### 1.2 Controls (no reusable component layer)

| Control kind | How it is built | Cite |
|---|---|---|
| Toolbar button | `Viewer::control(action)`: a 30x30 `div` with `Role::Button`, `aria_label`, `aria_keyshortcuts`, an inline SVG icon, `selected` background, 0.45 opacity when disabled, `.tooltip(Tip)`. Click goes to `dispatch(action, Origin::Toolbar)` | `viewport/controls/view.rs:72-163` |
| Focus ring | `KeyboardControl::keyboard_control` adds `focusable().tab_stop(true).focus_visible(...)` with a 2 px inset primary ring and the `selected` fill. `keyboard_swatch` is the variant for colour swatches | `shell/theme.rs:7-32` |
| Toolbar layout | One left-aligned flex row: Open, Save, Prev, Page, Next, Zoom-, %, Zoom+, Fit W, Fit H, Rotate L/R, Continuous, View mode, Hand, Edit, Print, Capture, then the file title (`flex_1`), the unsaved dot, Fullscreen, Settings and Menu. Items drop out at fixed width thresholds. There are no groups, separators or overflow menu | `viewport/controls/view.rs:165-317` |
| Edit (annotation) bar | A second row toggled by `Edit`: Highlight ... Image, Delete, Undo, Redo, Save As, plus colour swatches | `viewport/editor.rs:876-1080` |
| Style strip | Steppers for stroke, opacity and fill that float over the bottom of the page | `viewport/styles.rs:270` |
| Modal list ("menu", "settings", "recent", "confirm") | `Panel` enum, `Dialog { focus, previous, selected, scroll }`, rendered by `overlay()`: scrim, a 440 px `Role::Dialog` panel with a title and an `×` close button, then rows `label ... value` (`Role::Button`, `aria_selected`, hover and selected fill). `activate_row(index, delta)` runs a command or cycles a setting | `viewport/controls.rs:36-90,345-371,749-861`, `viewport/controls/view.rs:870-1218` |
| Settings | `LABELS` (9 rows) and `Preferences::value(row)`. Activating a row cycles its value (`change(row, ±1)`). There are no switches, selects or radio groups | `shell/settings.rs:16-29,82-118`, `viewport/controls.rs:761-768` |
| Hamburger "Menu" | `Action::Menu` collects the 29 reader commands plus about 50 other actions, keeps the enabled ones, and shows them in `Panel::Commands` as one flat list | `viewport/controls.rs:682-742` |
| Context menus | Right click on the page opens `Action::Menu`, the same full modal list. Right click or Shift+F10 on a tab opens `tab_menu` (5 actions) as the same modal | `viewport.rs:2388-2394`, `workspace/window.rs:451-457,1411-1427`, `viewport/controls.rs:326-343` |
| Form dialogs | OCR, Crop, Numbering, Output, Password, Combine and Optimize each have their own overlay or use the `Sheet` row list (rows with values, Tab/Up/Down/Enter) | `viewport/controls/{ocr,crop,numbering,output,protected,combine,optimize,sheet}.rs` |
| Text input | One custom `Field` entity (multiline, IME, bidi) with constructors `page`, `search`, `sidebar`, `note`, `range`, `prefix`, `composer`, `paragraph`. Visual style is fixed (finding 7) | `field.rs:198-260,1074-1158` |
| Lists | Thumbnails: canvas-painted rail with accessible overlay items (no page label text, no checkbox). Search results: `uniform_list`. Annotation comments: `gpui::list`. Bookmarks: div tree | `viewport/thumbnails.rs:246-460`, `viewport/find.rs:880`, `viewport/comments.rs:320-331`, `viewport/bookmarks.rs:73` |
| Tooltip | GPUI `.tooltip()` with a `Tip` view (bordered overlay box, `text_sm`). Used only on toolbar buttons and recent rows | `viewport/controls/view.rs:16-44,161,733,1130` |
| Notices | Inline banners stacked under the toolbar (error, update, OCR, scan, export) and window notices with Dismiss. These are not toasts | `viewport.rs:2713-2718`, `viewport/controls/view.rs:468,633`, `workspace/window.rs:1636-1680` |
| Status and progress | `status::outcome` (live region) and `status::progress` (`ProgressIndicator`) wrappers | `shell/status.rs:5-31` |

### 1.3 Window and title bar per OS

| OS | Next | Stable |
|---|---|---|
| macOS | `TitlebarOptions { title: product_name, ..Default }`: a standard opaque title bar with traffic lights and the title "EVB Viewer Next". Tabs are a separate row below it | `titleBarStyle: 'hidden'`, `trafficLightPosition {12, 11}`, `titleBarOverlay: true`. Tabs share the 36 px title row and start at x ≥ 80 px (`electron/window/titleBar.ts:15-21`, `app/assets/css/main.css:1453-1465`) |
| Windows | The same defaults: native caption | Hidden title bar with a 36 px `titleBarOverlay` (caption colours light `#eeede8`/`#222321`, dark `#171816`/`#fcfbf8`), `autoHideMenuBar`, and an in-row `WindowMenuButton` that opens the app menu (standalone Alt also opens it) (`titleBar.ts:4-27`, `WindowMenuButton.vue`) |
| Linux | `window_decorations` unset, so server-side decorations | Same as Windows. A `systemTitleBar` setting restores the native frame (`titleBar.ts:12-14`) |
| Available in GPUI 0.3 | `TitlebarOptions.appears_transparent`, `traffic_light_position`, `WindowDecorations::Client`, `WindowControlArea::{Drag, Close, Max, Min}`, `start_window_move`, `titlebar_double_click`, `show_window_menu` (gpui-0.3.0 `platform.rs:3053-3063,871`, `window.rs:767-775,3688-3732,7967`) | n/a |

### 1.4 macOS menu bar

| Stable (`electron/menu.ts:935-955`) | Next (`shell/mod.rs:57-81`) |
|---|---|
| App: About, Services, Hide, Hide Others, Show All, Quit (`menu.ts:918-931`). Settings is reached from the toolbar gear and the in-window app menu | Product: Settings, Check for Updates. There is no About, Services, Hide or Quit |
| File: Open, Open Recent, Save, Save As, Print, Print Current Page, Export DOCX, Export Raster (Images, Multi-page TIFF), PDF Maintenance (Repair and Save, Optimize), New Tab, Close Tab, with accelerators (`menu.ts:365-457`) | File: Open, New Tab, Open Recent, Close Tab |
| Edit: Undo, Redo, Cut, Copy, Paste, Select All, Find (`menu.ts:470-513`) | Edit: Cut, Copy, Paste, Select All (OS actions) |
| Pages (PDF only): Insert Pages, Rotate CW/CCW, Crop, Number Pages, Extract Selected, Delete Selected (`menu.ts:525-563`) | missing |
| View: Zoom In/Out, Actual Size, Fit Width/Height, Continuous Scroll, Single/Facing/Facing with First Single, Rotate View, Back/Forward, Capture Region, Assistant, New Pane Right/Down, Maximize Pane, Pen Tablet Mode, New Whiteboard, DevTools (`menu.ts:632-821`) | View: Fullscreen, Back, Forward, Toggle Sidebar, Split Right/Down, New Pane Right/Down |
| Annotate (PDF only): Annotations, Insert Image from File, Paste Image from Clipboard (`menu.ts:573-589`) | missing |
| Scan & OCR (when available): Clean Up Scan, Recognize Text, Review Text (`menu.ts:601-618`) | missing |
| Window: Minimize, Close, Move Tab to New Window, Move to Window ▸, Merge Window Into ▸, Bring All to Front (`menu.ts:832-878`) | Window: Move Tab to New Window, Move to Window ▸, Merge Window Into ▸, Quit |
| Help: Check for Updates, About (non-mac), Acknowledgements (`menu.ts:885-902`) | missing |

Why only four menus show: `menus()` builds the product menu plus File, Edit and View, then appends Window (`workspace::actions::items`) only when the `Session` global exists. Nothing else is constructed. The only path to the remaining commands is the in-window hamburger list. The menu is rebuilt on activation and locale change and compared with `menus::matches` (`shell/menus.rs:5-47`).

### 1.5 Focus, keyboard and action dispatch

| Layer | Mechanism | Cite |
|---|---|---|
| Command model | `Action` enum (`Reader(Command)` for the 29 registry commands, plus 54 other variants). `descriptor()` returns (id, i18n key, icon). `state(Focus)` returns enabled, visible, selected and target. `hint()` returns the shortcut text | `shell/commands.rs:6-80,153-312` |
| Shortcuts | `Action::shortcut(&KeyDownEvent)` matches modifiers and keys by hand, called from `Viewer::on_key` and from the workspace root `on_key_down` | `shell/commands.rs:425-500`, `viewport.rs:1409`, `workspace/window.rs:1684-1704` |
| Execution | `Viewer::dispatch(action, Origin, target)` revalidates state before running | `viewport/controls.rs:492` |
| GPUI actions | `actions!(workspace, [...])` for menu items. Handlers sit on the viewer root (`on_action`) and the workspace root | `shell/mod.rs:13-16`, `workspace/actions.rs:6-41`, `viewport.rs:2651-2710` |
| Keymap | `cx.bind_keys` only for `TextField`, `Note`, `PageNumber`, `SearchQuery` and `AssistantPanel` contexts | `field.rs:84-126`, `assistant/panel.rs:68-81` |
| Tab order | The workspace root handles Tab and Shift-Tab with `focus_next`/`focus_prev`. Controls opt in with `tab_stop(true)` | `workspace/window.rs:1686-1694`, `shell/theme.rs:10,19` |
| Modal focus | `show_panel` stores the previous focus handle and `dismiss` restores it | `viewport/controls.rs:345-394` |
| Zen Escape | `intercept_keystrokes` exits fullscreen on a bare Escape | `shell/mod.rs:25-36` |

### 1.6 Accessibility, i18n, icons

| Area | Next | Cite |
|---|---|---|
| Accessibility | AccessKit through GPUI: `role()`, `aria_label`, `aria_selected`, `aria_keyshortcuts`, `aria_description`, `aria_active_descendant`, live regions through `a11y_synthetic_children`, `on_a11y_action(Click)` for rows. The document text tree is synthetic | `shell/status.rs`, `viewport/controls/view.rs:1118-1182`, `viewport.rs:2311-2321` |
| i18n | `build.rs` runs `desktop/scripts/export-shell.mjs` on `packages/i18n-app/messages`, `packages/i18n-core` and `packages/contracts/readerCommands.ts`, and writes gzip catalogs to `OUT_DIR`. `Strings::text(key)` and `count(key, n)` handle plural rules. There are 9 locales and 29 reader commands | `build.rs:1-22`, `shell/catalog.rs:7-74,81-96` |
| Icons | 44 Phosphor 2.1.1 SVGs in `desktop/assets/phosphor/`, `include_bytes!` by name in `icons::svg(name)`, painted with `svg().data(..)`. Stable references about 186 distinct `ph:` names through `packages/icons` (an Iconify bundle that registers `<AppIcon>`) plus custom SVGs in `app/assets/icons/` | `shell/icons.rs:2-60`, `packages/icons/nuxtModule.ts:11-35` |

## 2. How Stable's UI is built

### 2.1 Primitive layer and the reka-ui part each wraps

| Stable primitive | File | Wraps reka-ui | Next equivalent today |
|---|---|---|---|
| AppButton (color primary/neutral/success/info/warning/error; variant solid/outline/soft/subtle/ghost/link; size xs-xl) | `app/components/ui/AppButton.vue`, `app/types/controls.ts:2-7` | none (`<button>`) | ad hoc divs |
| ToolbarButton (36 px square, 18 px icon, active/hover/disabled, tooltip with shortcut) | `app/components/ToolbarButton.vue` | none (uses AppTooltip) | `Viewer::control` (30 px, 19 px icon) |
| ToolbarSaveSplitButton (save + chevron menu) | `app/components/toolbar/ToolbarSaveSplitButton.vue` | DropdownMenu through AppDropdownMenu | none |
| AppDropdownMenu / Content / ItemBody (groups, labels, separators, checkbox items, submenus, kbd hints) | `app/components/ui/AppDropdownMenu*.vue` | DropdownMenuRoot, Trigger, Content, Portal, Item, CheckboxItem, Group, Label, Separator, Sub, SubTrigger, SubContent, ItemIndicator | none (modal list) |
| AppPopover | `ui/AppPopover.vue` | PopoverRoot, Trigger, Portal, Content | none |
| AppTooltip (700 ms delay, bottom, 8 px offset, collision padding 8, arrow, "useful only on overflow" mode) | `app/components/AppTooltip.vue:49-100` | TooltipRoot, Trigger, Portal, Content, Arrow | GPUI `.tooltip()` + `Tip` |
| AppModal (scrim, title, description, close, body, footer) | `ui/AppModal.vue` | DialogRoot, Trigger, Portal, Overlay, Content, Title, Description, Close, VisuallyHidden | `overlay()` Role::Dialog |
| AppSelect | `ui/AppSelect.vue` | SelectRoot, Trigger, Value, Portal, Content, Group, Item, ItemText, ItemIndicator | none (row cycling) |
| AppRadioGroup (list/card/table variants) | `ui/AppRadioGroup.vue` | RadioGroupRoot, Item, Indicator | none |
| AppSegmentedControl | `app/components/AppSegmentedControl.vue` | none (`role=radiogroup` of `role=radio` buttons) | none |
| AppSwitch | `ui/AppSwitch.vue` | none (`role=switch`) | `✓`/`—` row values |
| AppCheckbox | `ui/AppCheckbox.vue` | none (`role=checkbox`) | none |
| AppSlider | `app/components/AppSlider.vue` | SliderRoot, Track, Range, Thumb | steppers in style strip |
| AppInputNumber | `ui/AppInputNumber.vue` | NumberFieldRoot, Input, Increment, Decrement | `Field` + row ± |
| AppInput / AppSearchInput / AppFormField | `ui/AppInput.vue`, `AppSearchInput.vue`, `ui/AppFormField.vue` | none | `Field` |
| AppCollapsible | `ui/AppCollapsible.vue` | none (`aria-expanded`) | none |
| AppToast / AppToaster / AppToastDismissAll (bottom-right, 24 rem wide, 5000 ms, swipe right) | `ui/AppToast*.vue`, `AppToastDismissAll.vue` | ToastProvider, Viewport, Portal, Root, Title, Description, Action, Close | none (inline banners) |
| AppResizeSash (`role=separator`, aria-valuenow) | `AppResizeSash.vue` | none | pane splitter only |
| AppSidebarShell (icon tab row, heading, body) | `app/components/sidebar/AppSidebarShell.vue` | TabsRoot, TabsList, TabsTrigger | `sidebar_tabs` divs |
| AppAlert, AppBadge, AppKbd, AppSpinner, AppProgressBar (`role=progressbar`), AppProgressOverlay | `ui/`, `app/components/` | none | `status::progress` |
| PdfContextMenuBase (custom `role=menu`, roving focus, sections, grid variant) | `app/modules/pdf-viewer/components/PdfContextMenuBase.vue`, `app/assets/css/pdf-context-menu.css` | none | modal list |
| PdfNoteTooltip | `modules/pdf-viewer/components/PdfNoteTooltip.vue` | Tooltip context injection | none |

A live gallery of all primitives exists at `/_dev/controls` (`app/dev/ControlGallery.vue`, dev only).

### 2.2 Shell surfaces

| Surface | Stable implementation |
|---|---|
| Shell root | `modules/workspace-shell/components/AppShellRoot.vue`, `layout/WorkspaceShell.vue`, `EditorPanesHost.vue`, `EditorPanesGrid.vue`, `EditorPaneView.vue` |
| Title row and tabs | `layout/TabBar.vue`: 36 px row on `--app-tabbar-bg`, `-webkit-app-region: drag`, tabs `no-drag`. The active tab takes the toolbar colour with a top radius. Hairline dividers sit between tabs. Close is visible on the active tab and on hover. `+` button. Context menu through AppDropdownMenu at the pointer. Middle click closes, double click maximizes, drag reorder (`useTabDragReorder.ts`). `PaneSplitMenu.vue`, sidebar toggle at the row end. Top-edge panes share the row with the toolbar (`main.css:1467-1520`) |
| Toolbar | `modules/pdf-viewer/components/PdfToolbar.vue` + `WorkspacePdfToolbarView.vue`. Three sections. **Left:** sidebar toggle, search, Save split button, print, undo/redo. **Center:** back/forward, `PdfPageDropdown` (first, prev, page field "n / N", next, last), `PdfZoomDropdown` (zoom -, %, +, a menu with presets, Fit width/height, Single/Facing/Facing-first, Equalize widths, Zoom to area), fit width, fit height. **Right:** hand, text select, quick note, separator, `#editor-global-reader-tasks` teleport target filled by `ToolbarOverflowMenu.vue` (Annotate ▾, Scan & OCR ▾ dropdowns, ⋯ directory), fullscreen, `AssistantToolbarToggle`, settings. The row collapses by container queries (`@container (width < 38em/34em/31em/28.5em)`, `data-collapse-at`) into the ⋯ menu (`PdfToolbar.vue:439,561-590`) |
| Sidebar | `layout/WorkspaceSidebarHost.vue` (slide animation, `AppResizeSash` with 220-520 px, default 272, keyboard step 16; `app/constants/pdfLayout.ts:1-8`) → `PdfSidebar.vue` → `AppSidebarShell` tabs: Annotations (`ph:chat`), Pages (`ph:file`), Bookmarks (`ph:bookmark`), Search (`ph:magnifying-glass`) (`PdfSidebar.vue:520-532`) |
| Pages pane | `DocumentSidebarPagesPanel.vue`, `PdfThumbnails.vue`, `DocumentThumbnailList.vue` (virtualized), `DocumentThumbnailItem.vue` (label, selection checkbox), `PdfPageSelectionBar.vue`, footer `PdfSidebarPageNumbering.vue` (AppCollapsible "Number Pages" with range, style, prefix fields) |
| Search pane | `DocumentSearchPanel.vue`, `DocumentSearchBar.vue` (input, Aa / W / .* toggles, Search button, hint), `DocumentSearchResults.vue` (virtual rows: 36 px group, 100 px row) |
| Bookmarks pane | `DocumentBookmarkToolbar.vue`, `DocumentBookmarkTree*.vue`, `DocumentPanelEmptyState.vue`, `PdfOutlineContextMenu.vue` |
| Annotations pane | `PdfAnnotationsPanel.vue`, `PdfAnnotationCommentsList.vue` |
| Status bar | `modules/pdf-viewer/components/PdfStatusBar.vue`: 1.9 rem high, 12 px text, padding 0.3/0.75 rem, top border. It shows a folder button (reveal in folder) with the path and a tooltip, Size, Zoom, and the save state (dot, label, spinner, click to save). `AppUpdateStatusItem.vue` adds the version pill and update icon (`AppShellRoot.vue:226`) |
| Settings | A Start-screen section opened in a tab, not a modal (`useAppShellToolPages.ts:15-38`). `SettingsPage.vue` → `AppToolPageShell` → `SettingsContent.vue`: search filter plus sections General (theme radio table, language select with flags, UI scale radio table, system title bar switch, author name), Viewer defaults, Save, Pen tablet, Performance, Privacy, Shortcuts, Assistant, Updates and About |
| Dropdown menus | AppDropdownMenu: min 8 rem, radius 0.375 rem, overlay surface, hairline ring and popup shadow, 0.25 rem group padding, items at 14 px with 0.375 rem padding, highlight `--app-accent-soft-bg`, 100 ms scale-in (`AppDropdownMenuContent.vue` style). Toolbar menus use `app/assets/css/toolbar-menu.css` |
| Context menus | Page: `PdfPageContextMenu.vue` (page ops). Annotation and text selection: `annotations/PdfAnnotationContextMenu.vue` (copy, markups, add note, insert image, delete). Outline: `PdfOutlineContextMenu.vue`. Tab: TabBar's AppDropdownMenu |
| Tooltips | AppTooltip everywhere, including the shortcut label in `ToolbarButton` |
| Toasts | `AppToaster` bottom-right with a 1 rem gutter, lifted above the status bar (`main.css:898-900`). Failure toasts (`useFailureToast.ts`), dismiss-all |
| Dialogs | AppModal: max 32 rem wide, radius 0.75 rem, scrim, `--app-shadow-lg`, 1 rem padding, title in the display serif. Feature dialogs: OCR (`ocr-panel/OcrPopup.vue`, inside AppModal), crop, print, optimize, password, unencrypted save, dirty close, updates, managed library |
| Empty state | `PdfEmptyState.vue` + `StartRecentFiles.vue`: a Start page with Recent (searchable table with time column and row actions), Settings and Combine sections |
| Assistant | `modules/agent-panel/`, default 24 rem wide, resizable, model picker popover |

### 2.3 Theme switching in Stable

| Aspect | Behaviour | Cite |
|---|---|---|
| Modes | `light` or `dark` only. `normalizeTheme` maps anything else to light | `packages/contracts/settings.ts:91,155-157` |
| Mechanism | Exactly one of class `light`/`dark` on `<html>`. The boot script in `server/utils/staticDocumentHead.ts` paints the saved theme first, then `applyDocumentTheme` is the only writer | `app/composables/useDocumentTheme.ts:1-22` |
| Token switch | `:root` defines light values. `.dark { ... }` overrides them (two blocks) | `app/assets/css/main.css:186-301` (`.dark` at `:282-301`), `:303-756`, `.dark` at `:758-811` |
| color-scheme | `body { color-scheme: light }`, `.dark body { color-scheme: dark }`. The PDF layers force `only light` | `app/assets/css/reset.css:33-43`, `pdf-layers.css:56,145` |
| Native caption | `syncCaptionTheme` recolours the Windows/Linux overlay | `electron/settings.ts:302`, `electron/window/titleBar.ts:7-38` |
| Startup | The window background and startup overlay use the resolved theme | `electron/window.ts:712-736` |
| Per-surface dark overrides | Tab hover (`TabBar.vue`), context menu hovers and danger (`pdf-context-menu.css:9-14`), context grid shadow (`PdfContextMenuBase.vue:248`), progress edge (`AppProgressBar.vue:69`), crop and snip overlays (`PdfCropOverlay.vue:92`, `PdfRegionSnipOverlay.vue:211`), start rows (`StartRecentFiles.vue:584`), combine drop zone (`CombinePdfPage.vue:499`), note window (`PdfAnnotationNoteWindow.vue:614`: bg `#3d3520`, text `#e8dfc0`; light bg `#fff5a0`) |
| Page canvas | `--app-document-viewer-bg` `#f3f2ef` / `#191a19`. The page stays `#ffffff`. The page shadow is `0 1px 4px` of 18% inverted bg (light) or `0 1px 5px` of 44% black (dark) | `main.css:635-643,778-780` |
| Focus rings | Toolbar: 1 px inset `--app-primary`. Choices and segments: 2 px outline `--app-primary`, offset -2 px. Buttons: 3 px outline (`--app-focus-ring-width`). Tabs: 2 px inset `--app-text`. Forced colours use `Highlight` | `ToolbarButton.vue` style, `main.css:1078-1092`, `AppButton.vue` style, `TabBar.vue` style |
| Scrollbars | 12 px, transparent track, thumb `#a4a19b` / `#93918b`, hover `#8c8a84` / `#a7a49e` | `main.css:745-748,772-773` |
| Popovers | `--app-surface-overlay` `#fffefd` / `#302f2d`. Popup shadow light `0 8px 24px rgb(29 27 22/12%), 0 2px 6px rgb(29 27 22/6%)`, dark `0 6px 24px rgb(0 0 0/36%)` | `main.css:212,763-765` and the `--app-surface-overlay` lines in `:186-301` |

Next today: `Theme::new(dark)` in every render from `Settings.active.dark`. The same 9 fields serve every surface. The scrim, page, thumbnail and text-field colours ignore dark mode. There is no per-surface override and no forced-colours or high-contrast handling.

### 2.4 Non-colour tokens (root font 16 px × UI scale, `main.css:1335-1338`)

| Group | Values |
|---|---|
| Font family | UI: `'EVB Noto Sans', 'EVB Annotation Scripts', Arial, 'Helvetica Neue', Helvetica, system-ui, sans-serif` (variable woff2 subsets, `main.css:1-185`). Display: `Georgia, 'Iowan Old Style', 'Noto Serif', 'Times New Roman', serif`. Mono: `ui-monospace, 'SFMono-Regular', Menlo, ...` |
| Control text | xs 0.75 rem (line 1.333), sm 0.875 rem (line 1.4286), base 1 rem (1.5), 2xs 0.625 rem, 3xs 0.5 rem, kbd 0.6875 rem |
| Text sizes | tiny .5625, micro .6875, compact .68, badge .7, caption .72, fine .74, kicker .75, meta .78, secondary .8, body-sm .8125, body .875, ui .9, control .95, panel-title .9375, title-sm 1, title-md 1.05, title-lg 1.35, display 1.5625 rem |
| Weights | medium 500, semibold 600, heading 650, bold 700 |
| Line heights | tight 1, snug 1.18, text 1.35, body 1.45, control 1.25 rem |
| Radii | `--app-radius` 0.3125 rem (5 px; controls, toolbar buttons), xs .25, sm .3125, md .375 (menus, surfaces), lg .4, xl .45, 2xl .5, 3xl .75 (modals), full 999 px, page 2 px, fatal card 1 rem |
| Spacing | 3xs .125, 2xs .15, xs .2, sm .25, md .35, lg .375, xl .4, 2xl .45, 3xl .5, 4xl .55, 5xl .6, 6xl .625, 7xl .65, 8xl .7, 9xl .75, 10xl .85, 12xl 1, 13xl 1.05, 14xl 1.1, 15xl 1.25, 16xl 1.5, 17xl 1.75, 18xl 2, 19xl 2.25 rem |
| Control sizes | height xs 1.5, sm 2, md 2.25 rem. Toolbar control 2.25 rem, toolbar icon 1.125 rem, toolbar button padding .32 rem, group gap .125, section gap .5, separator 1 px × 1.25 rem. Icons xs .875, sm .95, md 1, lg 1.2 rem. Control icons 2xs .625 to lg 1.5 rem. Switch widths 1.75/2/2.25 rem. Focus ring 3 px |
| Rows | Tab bar 2.25 rem (36 px min on integrated title bar), tab close 1.25 rem, new-tab 3 rem wide. Toolbar row = 2.25 rem + 3 px + 2 × 0.25 rem ≈ 47 px. Status bar 1.9 rem. Sidebar rows: padding .45/.75 rem, gap .35, 13 px font, caption 11.5 px |
| Widths | Menu min 8 rem, context menu 13 rem, tab context 13.125 rem, save menu 11 rem, app menu 15 rem, overflow 14 rem, zoom menu 22 rem, modal 32 rem, toaster 24 rem, tooltip max 22 rem, floating panel max 28 rem, assistant 24 rem, OCR dialog 29.875 rem, print 36 rem, optimize 48 rem |
| Shadows | popup, sm `0 1px 3px 0 rgb(0 0 0/.1), 0 1px 2px -1px rgb(0 0 0/.1)`, lg light `0 18px 54px rgb(29 27 22/15%), 0 3px 10px rgb(29 27 22/8%)`, dark `0 18px 54px rgb(0 0 0/40%)`. Context panel light `0 14px 30px` 20% inverted, dark `0 18px 34px` 55% black |
| Motion | menu 100 ms, standard 150 ms, overlay 200 ms. ease-out `cubic-bezier(0,0,.2,1)`, standard `(.4,0,.2,1)`. Transitions fast .1 s, quick .12 s, standard .15 s, reorder .2 s |
| Opacity | disabled .5, toolbar disabled .4, muted .6, subtle .65 |
| Z layers | workspace overlay 30, floating chrome 40, progress 50, modal 60, preview 70, popover 80, menu 90, toast 100 |

### 2.5 Next `Theme` against Stable tokens

| Next field | Next light | Next dark | Closest Stable token | Stable light | Stable dark | Match |
|---|---|---|---|---|---|---|
| chrome | `#fcfbf8` | `#222321` | `--app-bg` / `--app-toolbar-bg` | `#fcfbf8` | `#222321` | yes |
| canvas | `#e7e5df` | `#191a19` | `--app-document-viewer-bg` | `#f3f2ef` | `#191a19` | light differs |
| overlay | `#fffefd` | `#302f2d` | `--app-surface-overlay` | `#fffefd` | `#302f2d` | yes |
| text | `#302f2d` | `#fcfbf8` | `--app-text` | `#302f2d` | `#fcfbf8` | yes |
| muted | `#585751` | `#c1beb7` | `--app-text-muted` (light `--app-text-toned` = `#585751`) | `#64625d` | `#c1beb7` | light differs slightly |
| border | `#dcd9d2` | `#454541` | `--app-border` | `#dcd9d2` | `#454541` | yes |
| primary | `#384f66` | `#b3cde4` | `--app-primary` | `#384f66` | `#b3cde4` | yes |
| selected (also used for hover) | `#dce8f3` | `#2a3e52` | active `--app-toolbar-control-active-bg`; hover `--app-chrome-hover` | `#e7e8e9`; `#eeede8` | `#363b3c`; `#343533` | no |
| warning | `#8a3612` | `#ffc497` | `--app-warning` / `--app-error` | `#f0b100` / `#e7000b` | `#fdc700` / `#ff6467` | no |
| (tab strip uses canvas) | `#e7e5df` | `#191a19` | `--app-tabbar-bg` | `#eeede8` | `#171816` | no |
| (scrim literal) | `#141c254f` | `#141c254f` | `--app-modal-scrim` | `#1f201e3d` | `#0000007a` | no |

The complete resolved light/dark table for all 144 colour tokens is in Appendix A.

## 3. Surface-by-surface gaps

| Surface | Stable | Next today | Missing primitives |
|---|---|---|---|
| Title bar and tabs | Tabs in the 36 px title row next to the traffic lights (x ≥ 80 px), drag region, `tabbar-bg`, active tab joins the toolbar, close on active or hover, `+`, sidebar toggle and split menu at the row end. Win/Linux: caption overlay + window menu button | Opaque system title bar "EVB Viewer Next", then a 32 px per-pane strip on `canvas`, `×` and `+` as text glyphs, reorder by drag, the tab menu as a modal | Transparent title bar with traffic-light inset, drag and double-click regions (`WindowControlArea`, `start_window_move`), client-side decorations and caption buttons on Win/Linux, tab with icon close, tab context menu (anchored) |
| Toolbar | Three centred groups, segmented page and zoom groups with hairline borders, 36 px buttons, separators, Save split button, Annotate ▾ and Scan & OCR ▾ dropdowns, ⋯ overflow by container width, assistant toggle | One left-aligned row of 30 px icons with page and zoom text, file title in the bar, fixed-width hiding, hamburger opens a flat modal | Toolbar group and section layout, segmented button group, dropdown button (label + chevron), split button, overflow collapse with a "More" menu, page-number input field in the bar, zoom dropdown |
| Sidebar shell | Resizable 220-520 px (default 272) with sash and slide animation. Icon tab row (4 tabs), heading with count, toggle in toolbar and title row | Fixed 200 px. 3 text tabs (Pages, Annotations, Bookmarks) whose icons probably do not paint. Search lives inside Pages. No heading or count. No toolbar toggle (menu and ⌘B only) | Resizable split (sash with keyboard), icon tab list with tooltips, panel header, slide transition |
| Pages pane | Virtual thumbnail list with page labels, selection checkboxes, selection bar, page context menu, collapsible "Number Pages" footer form | Canvas rail with current and selected rings, keyboard and drag reorder. No visible labels, no checkbox, no footer. Numbering is a modal | Virtual list of composite rows, checkbox, collapsible section, inline form fields |
| Search pane | Own tab: input, Aa / W / .* toggles, Search button, hint, virtual results grouped by page | In the Pages tab: query field (white box), Aa / ab / .* toggles, `uniform_list` results | Search input variant, toggle button, button, grouped virtual list |
| Bookmarks pane | Toolbar, tree, empty state, outline context menu | Div tree with selection, collapse and rename | Tree rows, empty-state block, context menu |
| Annotations pane | Comments list with filter | `gpui::list` with filter field | Themed input, list row |
| Status bar | Path with reveal button, Size, Zoom, save state, version pill with update icon | None. Zoom is in the toolbar, save state is a dot in the toolbar, update shows as a banner | Status bar layout, clickable status item, pill/badge, tooltip |
| Settings | Tab page with search filter and sections: radio tables (theme, UI scale), select with flags (language), switches, text input, sub-panels | Modal list of 9 label/value rows. Click or arrow cycles the value | Form field, radio group or segmented control, select, switch, text input, section header, scrollable page |
| Menus, overflow, dropdowns | Anchored reka DropdownMenu: groups, labels, separators, checkbox items, submenus, shortcut kbd, typeahead, roving focus | One centred modal list (`Panel::Commands`), up to about 80 rows, shortcut as a text value | Anchored popover, menu with items, separators, submenus, checkmarks and kbd, keyboard roving |
| Native menu bar | 8 menus with accelerators | 4 menus + product menu, no accelerators, Quit in Window | Menu builders for Pages, Annotate, Scan & OCR, Help, the standard app menu, keymap bindings so key equivalents show |
| Context menus | Page, annotation, text selection, outline and tab menus at the pointer, sectioned, with swatches | Right click on the page opens the full command modal. Tab right click opens a 5-row modal | Context menu anchored at a point, sectioned menu, colour swatch row |
| Dialogs and modals | AppModal: 32 rem, radius 12 px, shadow lg, serif title, description, footer buttons. Feature dialogs use real controls | 440 px panel, `rounded_lg`, `shadow_lg`, list rows instead of buttons, light-only scrim | Dialog with header, body and footer buttons, primary/secondary/destructive buttons, themed scrim |
| Toasts | Bottom-right stack, 5 s, swipe, actions, dismiss all, above the status bar | Inline banners under the toolbar and window notices with Dismiss | Toast stack with timers and actions |
| Tooltips | 700 ms delay, bottom with arrow, collision handling, shortcut part in muted colour, overflow-only mode | GPUI tooltip on toolbar buttons and recent rows only. Label and shortcut in one string | Tooltip style (label + kbd), tooltip on all icon controls |
| Annotation tools | Annotate ▾ dropdown, `PdfAnnotationToolbar` and `PdfAnnotationStyleEditor` (slider, fill control, colour), quick note button | Separate edit row with 16 icon buttons and swatches. Floating style strip with steppers | Dropdown menu, slider, colour swatch picker, popover editor |
| OCR and scan | Scan & OCR ▾ dropdown. OCR in AppModal with language picker, setting rows, progress bar. Scan cleanup workspace with its own toolbar and thumbnail rail | OCR modal with rows (`controls/ocr.rs`). Scan cleanup workspace (`viewport/scan.rs`) | Dialog form controls, language multi-select list, progress bar |
| Assistant | Resizable 24 rem panel below the toolbar, model picker popover, accent swatches | Fixed 384 px panel, inline model picker list | Resizable split, popover |
| Find bar | Sidebar search tab (plus a compact inline bar on phones) | Sidebar query field | Same as search pane |
| Empty / welcome | Start page: Recent table with search, time column, row actions, Settings and Combine sections | "No file open", one primary Open button with the shortcut, recent list below | Card/section layout, table rows with actions, search input |
| Dark mode | Full token override, per-surface overrides, caption colours, colour-scheme, scrollbars | 9 colours flip. Scrim, text fields, thumbnails and page fills are fixed. The light canvas and selected colours differ from Stable | A complete token table (Appendix A) and theming of `Field`, the scrim and the overlays |

## 4. UI primitives Next needs

| Primitive | Stable source | Next has | Usable now? |
|---|---|---|---|
| Design tokens module (colours light/dark, spacing, radii, type, shadows, motion, z) | `main.css` | `Theme` with 9 colours | Partly. Extend in place with the Appendix A names |
| Button (variants: solid, outline, soft, ghost, link; tones primary, neutral, error; sizes) | AppButton | ad hoc divs + `keyboard_control` | No |
| Icon button / toolbar button with tooltip and active state | ToolbarButton | `Viewer::control` | Partly (wrong size and state colours; tied to `Viewer`) |
| Segmented button group | toolbar groups, AppSegmentedControl | none | No |
| Dropdown button (label + chevron) and split button | ToolbarOverflowMenu triggers, ToolbarSaveSplitButton | none | No |
| Anchored popover (position, flip, collision, outside-click and Escape dismissal, focus return) | reka Popover | none (`anchored()`/`deferred()` unused) | No. GPUI 0.3 provides `anchored` and `deferred` |
| Menu (items, groups, labels, separators, checkbox items, submenus, kbd, roving focus, typeahead) | AppDropdownMenuContent | `Panel::Commands` modal rows (keyboard OK) | Row keyboard logic is reusable; presentation is not |
| Context menu at the pointer | PdfContextMenuBase, TabBar menu | modal | No |
| Tooltip (delay, placement, label + kbd) | AppTooltip | GPUI `.tooltip` + `Tip` | Yes as a base |
| Dialog (scrim, header, description, body, footer buttons, focus trap and return) | AppModal | `overlay()`, `sheet_overlay()` | Partly (focus return exists; layout and buttons missing) |
| Toast stack (timer, action, dismiss, dismiss all, live region) | AppToaster | `status::outcome` live region, banners | Live-region part only |
| Text input variants (single line, search with icon and clear, number with steppers, multiline), themed, scaled | AppInput, AppSearchInput, AppInputNumber | `Field` (IME and bidi solid) | Engine yes, styling no (finding 7) |
| Select / combobox | AppSelect | row cycling | No |
| Radio group (list, card, table) | AppRadioGroup | none | No |
| Switch | AppSwitch | `✓`/`—` | No |
| Checkbox | AppCheckbox | none | No |
| Slider | AppSlider | ± steppers | No |
| Collapsible / disclosure | AppCollapsible | bookmarks tree collapse only | No |
| Tabs (sidebar icon tabs, settings sections) | AppSidebarShell (reka Tabs) | `sidebar_tabs` divs with `Role::Tab` | Partly (icons broken) |
| Document tab strip in the title bar | TabBar | per-pane strip | Partly (model, drag, a11y exist) |
| Resizable split / sash with keyboard | AppResizeSash, editor sash | pane splitter (4 px) | Partly. Generalize it to the sidebar and assistant |
| Virtual list of rich rows | DocumentThumbnailList, search results | `uniform_list`, `list`, canvas rail | Yes for lists. The thumbnail row needs label and checkbox |
| Tree view | DocumentBookmarkTree | bookmarks rows | Partly |
| Status bar item and badge/pill | PdfStatusBar, AppBadge, AppUpdateStatusItem | none | No |
| Progress bar and spinner | AppProgressBar, AppSpinner | `status::progress`, 3 px bar | Partly |
| Kbd hint | AppKbd | text from `hint()` | No |
| Empty-state block | DocumentPanelEmptyState | ad hoc | No |
| Scrollbar styling | `.app-scrollbar` | custom reader scrollbar only | Partly |
| Window chrome (transparent title bar, drag region, caption buttons on Win/Linux, window menu button) | titleBar.ts, TabBar, WindowMenuButton | default decorations | No. The GPUI APIs exist (1.3) |
| Native menu completeness and accelerators | electron/menu.ts | `shell::menus` | Partly |
| UI font | EVB Noto Sans | system font | No (needs TTF/OTF embedding; Stable ships only woff2 subsets in `public/fonts/noto-sans/`) |

## 5. Defects found on the way (in scope for the parity work)

| Defect | Cite | Note |
|---|---|---|
| Sidebar tab icons use `svg().path()` without an asset source | `viewport/comments.rs:503`, `application.rs:330` | From code; not observed on screen. Switch to `icons::svg(name)` with `svg().data` |
| Text fields fixed to light colours, 20 px text and a red caret | `field.rs:50,1152-1153,1204,1494` | Visible in dark mode and at every UI scale |
| Modal scrim does not follow the theme | 8 sites of `rgba(0x141c254f)` | Stable uses `--app-modal-scrim` per mode |
| macOS app menu lacks About, Hide and Quit; Quit is under Window | `shell/mod.rs:42-48`, `workspace/actions.rs:126` | macOS convention and Stable put Quit in the app menu |
| Native menus show no shortcuts | `shell/commands.rs:425`, gpui macOS `platform.rs:425` | Needs `KeyBinding`s for the menu actions; watch for double dispatch with `Action::shortcut` (ledger 7.2) |

## Appendix A. Stable colour tokens, resolved light and dark

Generated from `app/assets/css/main.css` (`:root` and `.dark` blocks) by a research script that P02a ports into `scripts/`. `color-mix` and `oklch` are evaluated in OKLab/sRGB with premultiplied alpha. 8-digit hex carries alpha. Tokens defined only inside components are listed after the main table.

| Token | Light | Dark | Light source | Dark source |
|---|---|---|---|---|
| `--app-color-neutral-50` | `#fcfbf8` | `#fcfbf8` | `#fcfbf8` | `same` |
| `--app-color-neutral-100` | `#eeede8` | `#eeede8` | `#eeede8` | `same` |
| `--app-color-neutral-200` | `#dcd9d2` | `#dcd9d2` | `#dcd9d2` | `same` |
| `--app-color-neutral-300` | `#c1beb7` | `#c1beb7` | `#c1beb7` | `same` |
| `--app-color-neutral-400` | `#a29f98` | `#a29f98` | `#a29f98` | `same` |
| `--app-color-neutral-500` | `#6f6c65` | `#6f6c65` | `#6f6c65` | `same` |
| `--app-color-neutral-600` | `#585751` | `#585751` | `#585751` | `same` |
| `--app-color-neutral-700` | `#454541` | `#454541` | `#454541` | `same` |
| `--app-color-neutral-800` | `#302f2d` | `#302f2d` | `#302f2d` | `same` |
| `--app-color-neutral-900` | `#222321` | `#222321` | `#222321` | `same` |
| `--app-color-neutral-950` | `#171816` | `#171816` | `#171816` | `same` |
| `--app-color-brand-100` | `#dce8f3` | `#dce8f3` | `#dce8f3` | `same` |
| `--app-color-brand-200` | `#b3cde4` | `#b3cde4` | `#b3cde4` | `same` |
| `--app-color-brand-300` | `#91b3cf` | `#91b3cf` | `#91b3cf` | `same` |
| `--app-color-brand-500` | `#617f9b` | `#617f9b` | `#617f9b` | `same` |
| `--app-color-brand-700` | `#384f66` | `#384f66` | `#384f66` | `same` |
| `--app-color-brand-800` | `#2a3e52` | `#2a3e52` | `#2a3e52` | `same` |
| `--app-color-error-400` | `#ff6467` | `#ff6467` | `oklch(70.4% 0.191 22.216)` | `same` |
| `--app-color-error-500` | `#fb2c36` | `#fb2c36` | `oklch(63.7% 0.237 25.331)` | `same` |
| `--app-color-error-600` | `#e7000b` | `#e7000b` | `oklch(57.7% 0.245 27.325)` | `same` |
| `--app-color-warning-400` | `#fdc700` | `#fdc700` | `oklch(85.2% 0.199 91.936)` | `same` |
| `--app-color-warning-500` | `#f0b100` | `#f0b100` | `oklch(79.5% 0.184 86.047)` | `same` |
| `--app-color-info-400` | `#51a2ff` | `#51a2ff` | `oklch(70.7% 0.165 254.624)` | `same` |
| `--app-color-info-500` | `#2b7fff` | `#2b7fff` | `oklch(62.3% 0.214 259.815)` | `same` |
| `--app-modal-scrim` | `#1f201e3d` | `#0000007a` | `rgb(31 32 30 / 24%)` | `rgb(0 0 0 / 48%)` |
| `--app-bg` | `#fcfbf8` | `#222321` | `var(--app-color-neutral-50)` | `var(--app-color-neutral-900)` |
| `--app-bg-elevated` | `#f5f4f0` | `#302f2d` | `#f5f4f0` | `var(--app-color-neutral-800)` |
| `--app-surface-overlay` | `#fffefd` | `#302f2d` | `#fffefd` | `var(--app-bg-elevated)` |
| `--app-bg-muted` | `#eeede8` | `#302f2d` | `var(--app-color-neutral-100)` | `var(--app-color-neutral-800)` |
| `--app-bg-accented` | `#dcd9d2` | `#454541` | `var(--app-color-neutral-200)` | `var(--app-color-neutral-700)` |
| `--app-bg-inverted` | `#171816` | `#fcfbf8` | `var(--app-color-neutral-950)` | `var(--app-color-neutral-50)` |
| `--app-text` | `#302f2d` | `#fcfbf8` | `var(--app-color-neutral-800)` | `var(--app-color-neutral-50)` |
| `--app-text-toned` | `#585751` | `#c1beb7` | `var(--app-color-neutral-600)` | `var(--app-color-neutral-300)` |
| `--app-text-muted` | `#64625d` | `#c1beb7` | `#64625d` | `var(--app-color-neutral-300)` |
| `--app-text-dimmed` | `#6f6c65` | `#a29f98` | `var(--app-color-neutral-500)` | `var(--app-color-neutral-400)` |
| `--app-text-highlighted` | `#222321` | `#ffffff` | `var(--app-color-neutral-900)` | `#ffffff` |
| `--app-text-inverted` | `#ffffff` | `#222321` | `#ffffff` | `var(--app-color-neutral-900)` |
| `--app-border` | `#dcd9d2` | `#454541` | `var(--app-color-neutral-200)` | `var(--app-color-neutral-700)` |
| `--app-border-accented` | `#c1beb7` | `#6f6c65` | `var(--app-color-neutral-300)` | `var(--app-color-neutral-500)` |
| `--app-border-inverted` | `#222321` | `#ffffff` | `var(--app-color-neutral-900)` | `#ffffff` |
| `--app-warning` | `#f0b100` | `#fdc700` | `var(--app-color-warning-500)` | `var(--app-color-warning-400)` |
| `--app-error` | `#e7000b` | `#ff6467` | `var(--app-color-error-600)` | `var(--app-color-error-400)` |
| `--app-info` | `#2b7fff` | `#51a2ff` | `var(--app-color-info-500)` | `var(--app-color-info-400)` |
| `--app-progress-track` | `#e0ddd6` | `#5e5d5a` | `color-mix(in oklab, var(--app-border) 80%, var(--app-bg-muted) 20%)` | `color-mix(in oklab, var(--app-border) 85%, var(--app-text) 15%)` |
| `--app-progress-indicator` | `#384f66` | `#b3cde4` | `var(--app-primary)` | `same` |
| `--app-progress-edge-accent` | `#617f9b` | `#91b3cf` | `var(--app-color-brand-500)` | `var(--app-color-brand-300)` |
| `--app-field-border` | `#c1beb7` | `#5f5f5a` | `var(--app-color-neutral-300)` | `color-mix(in oklab, var(--app-border) 70%, var(--app-text-dimmed))` |
| `--app-choice-selected-bg` | `#e2e0d9` | `#4b4c4a` | `color-mix(in oklab, var(--app-bg-elevated) 25%, var(--app-bg-accented) 75%)` | `color-mix(in oklab, var(--app-bg) 78%, var(--app-text) 22%)` |
| `--app-choice-selected-border` | `#a9a69f` | `#777773` | `color-mix(in oklab, var(--app-border) 55%, var(--app-text-dimmed) 45%)` | `color-mix(in oklab, var(--app-border) 70%, var(--app-text) 30%)` |
| `--app-accent-soft-bg` | `#e7e8e9` | `#363b3c` | `color-mix(in oklab, var(--app-primary) 10%, var(--app-bg))` | `color-mix(in oklab, var(--app-primary) 16%, var(--app-bg))` |
| `--app-primary` | `#384f66` | `#b3cde4` | `var(--app-color-brand-700)` | `var(--app-color-brand-200)` |
| `--app-primary-hover` | `#2a3e52` | `#dce8f3` | `var(--app-color-brand-800)` | `var(--app-color-brand-100)` |
| `--app-primary-fg` | `#ffffff` | `#222321` | `#ffffff` | `var(--app-bg)` |
| `--app-success` | `#086724` | `#54bf66` | `oklch(45% 0.13 147)` | `oklch(72% 0.16 147)` |
| `--app-window-bg` | `#fcfbf8` | `#222321` | `var(--app-bg)` | `same` |
| `--app-chrome` | `#fcfbf8` | `#222321` | `var(--app-bg)` | `same` |
| `--app-chrome-hover` | `#eeede8` | `#343533` | `var(--app-bg-muted)` | `color-mix(in oklab, var(--app-bg) 90%, var(--app-text))` |
| `--app-chrome-subtle-hover` | `#dcd9d285` | `#45454185` | `color-mix(in oklab, var(--app-border) 52%, transparent)` | `same` |
| `--app-tabbar-bg` | `#eeede8` | `#171816` | `var(--app-bg-muted)` | `var(--app-color-neutral-950)` |
| `--app-toolbar-bg` | `#fcfbf8` | `#222321` | `var(--app-chrome)` | `same` |
| `--app-toolbar-border` | `#dcd9d2` | `#454541` | `var(--app-border)` | `same` |
| `--app-toolbar-separator` | `#dcd9d2` | `#454541` | `var(--app-border)` | `same` |
| `--app-toolbar-control-hover-bg` | `#eeede8` | `#343533` | `var(--app-chrome-hover)` | `same` |
| `--app-toolbar-control-hover-border` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-toolbar-control-active-bg` | `#e7e8e9` | `#363b3c` | `var(--app-accent-soft-bg)` | `same` |
| `--app-toolbar-control-active-hover-bg` | `#d8dcde` | `#41474a` | `color-mix(in oklab, var(--app-primary) 17%, var(--app-bg))` | `color-mix(in oklab, var(--app-primary) 24%, var(--app-bg))` |
| `--app-toolbar-control-active-border` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-toolbar-control-active-hover-border` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-control-active-bg` | `#e7e8e9` | `#363b3c` | `var(--app-toolbar-control-active-bg)` | `same` |
| `--app-control-active-hover-bg` | `#d8dcde` | `#41474a` | `var(--app-toolbar-control-active-hover-bg)` | `same` |
| `--app-control-active-border` | `#00000000` | `#00000000` | `var(--app-toolbar-control-active-border)` | `same` |
| `--app-control-active-hover-border` | `#00000000` | `#00000000` | `var(--app-toolbar-control-active-hover-border)` | `same` |
| `--app-sidebar-bg` | `#fcfbf8` | `#222321` | `var(--app-bg)` | `same` |
| `--app-sidebar-scrim-bg` | `#1f201e3d` | `#0000007a` | `var(--app-modal-scrim)` | `same` |
| `--app-sidebar-border` | `#dcd9d2` | `#454541` | `var(--app-border)` | `same` |
| `--app-sidebar-control-hover-bg` | `#eeede8` | `#343533` | `var(--app-chrome-hover)` | `same` |
| `--app-toolbar-control-inactive-fg` | `#393835` | `#f1f0ec` | `color-mix(in oklab, var(--app-text) 82%, var(--app-text-muted) 18%)` | `same` |
| `--app-toolbar-control-hover-fg` | `#302f2d` | `#fcfbf8` | `var(--app-text)` | `same` |
| `--app-toolbar-control-disabled-fg` | `#716f6a` | `#b1aea8` | `color-mix(in oklab, var(--app-text-muted) 88%, var(--app-border) 12%)` | `same` |
| `--app-toolbar-group-bg` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-toolbar-group-border` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-toolbar-focus-ring` | `#384f66` | `#b3cde4` | `var(--app-primary)` | `same` |
| `--app-toolbar-menu-trigger-fg` | `#302f2d` | `#fcfbf8` | `var(--app-text)` | `same` |
| `--app-toolbar-menu-popover-bg` | `#fffefd` | `#302f2d` | `var(--app-surface-overlay)` | `same` |
| `--app-nav-bg-hover` | `#eeede8` | `#343533` | `var(--app-chrome-hover)` | `same` |
| `--app-nav-bg-active` | `#e7e8e9` | `#363b3c` | `var(--app-control-active-bg)` | `same` |
| `--app-nav-bg-active-hover` | `#d8dcde` | `#41474a` | `var(--app-control-active-hover-bg)` | `same` |
| `--app-nav-border-active` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-editor-pane-grid-bg` | `#fcfbf8` | `#222321` | `var(--app-window-bg)` | `same` |
| `--app-editor-sash-bg` | `#dcd9d2ad` | `#454541ad` | `color-mix(in oklab, var(--app-border) 68%, transparent)` | `same` |
| `--app-editor-sash-bg-hover` | `#8f98a0` | `#83919c` | `color-mix(in oklab, var(--app-primary) 45%, var(--app-border) 55%)` | `color-mix(in oklab, var(--app-primary) 58%, var(--app-border))` |
| `--app-status-bar-bg` | `#fcfbf8` | `#222321` | `var(--app-chrome)` | `same` |
| `--app-status-bar-divider` | `#dcd9d2` | `#454541` | `var(--app-border)` | `same` |
| `--app-status-folder-hover-bg` | `#eeede8` | `#343533` | `var(--app-chrome-hover)` | `same` |
| `--app-status-folder-hover-border` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-document-viewer-bg` | `#f3f2ef` | `#191a19` | `#f3f2ef` | `#191a19` |
| `--app-document-page-bg` | `#ffffff` | `#ffffff` | `#ffffff` | `same` |
| `--app-document-thumbnails-background` | `#fcfbf8` | `#222321` | `var(--app-sidebar-bg)` | `same` |
| `--app-document-page-shadow-color` | `#1718162e` | `#00000070` | `color-mix(in srgb, var(--app-bg-inverted) 18%, transparent)` | `color-mix(in srgb, #000 44%, transparent)` |
| `--app-pdf-viewer-bg` | `#f3f2ef` | `#191a19` | `var(--app-document-viewer-bg)` | `same` |
| `--app-pdf-page-bg` | `#ffffff` | `#ffffff` | `var(--app-document-page-bg)` | `same` |
| `--app-start-bg` | `#fcfbf8` | `#1d1e1c` | `var(--app-bg)` | `color-mix(in oklab, var(--app-bg) 92%, black 8%)` |
| `--app-start-card-bg` | `#fcfbf8` | `#222321` | `var(--app-bg)` | `same` |
| `--app-start-card-border` | `#dcd9d2e0` | `#454541e0` | `color-mix(in oklab, var(--app-border) 88%, transparent)` | `same` |
| `--app-start-row-divider` | `#dcd9d299` | `#45454199` | `color-mix(in oklab, var(--app-border) 60%, transparent)` | `same` |
| `--app-start-row-hover-bg` | `#eeede8` | `#383937` | `var(--app-chrome-hover)` | `color-mix(in oklab, var(--app-bg) 88%, var(--app-text) 12%)` |
| `--app-assistant-user-bg` | `#dcd9d2` | `#454541` | `var(--app-bg-accented)` | `same` |
| `--app-assistant-image-overlay-bg` | `#000000d9` | `#000000d9` | `rgb(0 0 0 / 85%)` | `same` |
| `--app-assistant-image-overlay-text` | `#ffffff` | `#ffffff` | `#fff` | `same` |
| `--app-file-icon-pdf-fill` | `#fff6f4` | `#2f2725` | `oklch(98% 0.012 30)` | `oklch(28% 0.012 30)` |
| `--app-file-icon-pdf-stroke` | `#ddbbb5` | `#5b403b` | `oklch(82% 0.04 30)` | `oklch(40% 0.04 30)` |
| `--app-file-icon-pdf-fold` | `#fedbd5` | `#4b302c` | `oklch(92% 0.04 30)` | `oklch(34% 0.04 30)` |
| `--app-file-icon-pdf-badge` | `#d73337` | `#e64343` | `oklch(58% 0.2 25)` | `oklch(62% 0.2 25)` |
| `--app-file-icon-djvu-fill` | `#f1faff` | `#232a2e` | `oklch(98% 0.012 235)` | `oklch(28% 0.012 235)` |
| `--app-file-icon-djvu-stroke` | `#acc9db` | `#324b5a` | `oklch(82% 0.04 235)` | `oklch(40% 0.04 235)` |
| `--app-file-icon-djvu-fold` | `#cceafc` | `#223b4a` | `oklch(92% 0.04 235)` | `oklch(34% 0.04 235)` |
| `--app-file-icon-djvu-badge` | `#0078af` | `#0891c9` | `oklch(54% 0.13 235)` | `oklch(62% 0.13 235)` |
| `--app-file-icon-image-fill` | `#f3fbf4` | `#252b26` | `oklch(98% 0.012 150)` | `oklch(28% 0.012 150)` |
| `--app-file-icon-image-stroke` | `#b3ccb7` | `#384e3c` | `oklch(82% 0.04 150)` | `oklch(40% 0.04 150)` |
| `--app-file-icon-image-fold` | `#d3edd7` | `#293e2d` | `oklch(92% 0.04 150)` | `oklch(34% 0.04 150)` |
| `--app-file-icon-image-badge` | `#218a45` | `#399d57` | `oklch(56% 0.14 150)` | `oklch(62% 0.14 150)` |
| `--app-file-icon-badge-fg` | `#ffffff` | `#ffffff` | `#ffffff` | `same` |
| `--app-file-icon-doc-fill` | `#f2f6f8` | `#27292b` | `oklch(97% 0.005 235)` | `oklch(28% 0.005 235)` |
| `--app-file-icon-doc-stroke` | `#bdc6cb` | `#42494d` | `oklch(82% 0.012 235)` | `oklch(40% 0.012 235)` |
| `--app-file-icon-doc-fold` | `#dae3e8` | `#32393d` | `oklch(91% 0.012 235)` | `oklch(34% 0.012 235)` |
| `--app-file-icon-doc-line` | `#a4acb1` | `#80878c` | `oklch(74% 0.012 235)` | `oklch(62% 0.012 235)` |
| `--app-pdf-color-swatch-border` | `#bab7b1` | `#757471` | `color-mix(in srgb, var(--app-border) 80%, var(--app-text) 20%)` | `color-mix(in srgb, var(--app-border) 74%, var(--app-text) 26%)` |
| `--app-search-highlight-bg` | `#ffe60052` | `#ffc80059` | `rgb(255 230 0 / 32%)` | `rgb(255 200 0 / 35%)` |
| `--app-search-highlight-current-bg` | `#ff96006b` | `#ffaa0075` | `rgb(255 150 0 / 42%)` | `rgb(255 170 0 / 46%)` |
| `--app-search-highlight-current-outline` | `#ff6400b8` | `#ff8200bd` | `rgb(255 100 0 / 72%)` | `rgb(255 130 0 / 74%)` |
| `--app-pdf-search-highlight-bg` | `#ffe60052` | `#ffc80059` | `var(--app-search-highlight-bg)` | `same` |
| `--app-pdf-search-highlight-current-bg` | `#ff96006b` | `#ffaa0075` | `var(--app-search-highlight-current-bg)` | `same` |
| `--app-document-search-result-highlight-bg` | `#ffe60052` | `#ffc80059` | `var(--app-search-highlight-bg)` | `same` |
| `--app-document-search-result-focus-ring` | `#384f6685` | `#b3cde4a8` | `color-mix(in oklab, var(--app-primary) 52%, transparent)` | `color-mix(in oklab, var(--app-primary) 66%, transparent)` |
| `--app-pdf-context-menu-divider` | `#dcd9d2` | `#454541` | `var(--app-border)` | `same` |
| `--app-pdf-context-menu-item-fg` | `#302f2d` | `#fcfbf8` | `var(--app-text)` | `same` |
| `--app-pdf-context-menu-swatch-border` | `#bbb8b2` | `#6a6964` | `color-mix(in oklab, var(--app-border) 74%, var(--app-text-muted) 26%)` | `color-mix(in oklab, var(--app-border) 68%, var(--app-text-muted) 32%)` |
| `--app-pdf-context-menu-panel-action-border` | `#dcd9d2` | `#454541d1` | `var(--app-border)` | `color-mix(in oklab, var(--app-border) 82%, transparent 18%)` |
| `--app-image-placement-shadow` | `#0000004c` | `#00000080` | `rgb(0 0 0 / 0.3)` | `rgb(0 0 0 / 0.5)` |
| `--app-pdf-text-selection-bg` | `#0000ff40` | `#ffc80059` | `rgb(0 0 255 / 0.25)` | `rgb(255 200 0 / 0.35)` |
| `--app-pdf-link-hover-bg` | `#ffff0033` | `#ffff0040` | `rgb(255 255 0 / 0.2)` | `rgb(255 255 0 / 0.25)` |
| `--app-scrollbar-track` | `#00000000` | `#00000000` | `transparent` | `same` |
| `--app-scrollbar-thumb` | `#a4a19b` | `#93918b` | `color-mix(in oklab, var(--app-border) 55%, var(--app-text-muted) 45%)` | `color-mix(in oklab, var(--app-border) 35%, var(--app-text-muted) 65%)` |
| `--app-scrollbar-thumb-hover` | `#8c8a84` | `#a7a49e` | `color-mix(in oklab, var(--app-border) 35%, var(--app-text-muted) 65%)` | `color-mix(in oklab, var(--app-border) 20%, var(--app-text-muted) 80%)` |

Component-local tokens:

| Token | Light | Dark | Source |
|---|---|---|---|
| `--app-tab-divider` | `#dcd9d28c` | `#4545418c` | `color-mix(in oklab, var(--app-border) 55%, transparent)` |
| `--app-tab-hover-bg` | `#f4f3ef` | `#242523` | `color-mix(in oklab, var(--app-tabbar-bg) 55%, var(--app-bg) 45%)` / dark `color-mix(in oklab, var(--app-tabbar-bg) 93%, var(--app-text) 7%)` |
| `tab active (split-inactive)` | `#f6f5f1` | `#1d1e1c` | `color-mix(in oklab, var(--app-toolbar-bg) 55%, var(--app-tabbar-bg))` |
| `--app-pdf-context-menu-item-hover-bg` | `#e7e8e9` | `#434647` | `color-mix(in oklab, var(--app-bg) 90%, var(--app-primary) 10%)` / dark `color-mix(in oklab, var(--app-bg-elevated) 84%, var(--app-primary) 16%)` |
| `--app-pdf-context-menu-danger-fg` | `#b22c23` | `#ff8986` | `color-mix(in oklab, var(--app-error) 72%, var(--app-text) 28%)` / dark `color-mix(in oklab, var(--app-error) 78%, var(--app-text) 22%)` |
| `dropdown item primary hover` | `#384f661a` | `#b3cde41a` | `color-mix(in oklab, var(--app-primary) 10%, transparent)` |
| `--app-pdf-note-bg (PdfAnnotationNoteWindow.vue:599,615)` | `#fff5a0` | `#3d3520` | `#fff5a0` / dark `#3d3520` |
