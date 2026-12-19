# Folio design system

Canonical tokens live in `app/assets/css/main.css`, and `stylelint.config.mjs` enforces token usage for app chrome (`evb/known-custom-properties`, `evb/chrome-values`, and `declaration-property-value-disallowed-list`).

## Workspace

The file is the primary surface. Keep the page white unless the document or a reading mode supplies another color. The light canvas is warm gray (`--app-document-viewer-bg`), the controls sit on `--app-chrome`, and menus and dialogs use `--app-surface-overlay`. The ink accent (`--app-primary`) marks the current position, selected values, links and the main action. Use semantic colors for warnings, failures and completion. A document annotation keeps its own color.

Use the UI face (`--app-font-ui`) for controls, filenames, labels, numbers and body copy. Reserve `--app-font-display` for page, panel and dialog headings. A thin line along the top edge marks the active tab. An unsaved change has its own dot and a save action in the status bar.

A single pane puts the file strip first. Each split pane keeps its own tabs, and the document toolbar is shared. Desktop uses the operating system's menu. A wide browser puts File, Edit, Pages, View and Help beside the tabs. Narrow windows and splits gather them under Menu. Keep the controls that operate on a file out of Start.

- **Menus** group commands by the object they change. Page rotation belongs under Pages and temporary view rotation belongs under View. Separate destructive actions from ordinary ones. Keep More tools searchable even when a command is also on the toolbar.
- **Sidebars** stay open for repeated work. In Pages, a leading line marks the current page and a checkbox marks selection. The page position, document label and bookmark title have different meanings. Only show a distinct label or title if the document supplies it.
- **Dialogs** summarize the current choices before revealing detailed options. Keep the title, fields and footer aligned. Preserve scope and other choices when moving between the main task and a detail view. Use a single prominent action, a quiet Cancel and a separate destructive command when needed.
- **Small displays** use the full-screen task page, a close or back control and a reachable bottom action. Reserve room for the touch target around the icon or label. In forced colors, keep active and focused states distinguishable when shadows and fills disappear.

See [the workspace guide](user/workspace.md) for command paths and [visual review](visual-review.md) for reproducible states.

## Preferred chrome scales

- **Spacing (`rem`):** use `--app-space-3xs` (`0.125rem`) and `--app-space-sm` (`0.25rem`) for tight gaps, `--app-space-lg` (`0.375rem`) and `--app-space-3xl` (`0.5rem`) for control padding, and `--app-space-9xl` (`0.75rem`), `--app-space-12xl` (`1rem`), or `--app-space-16xl` (`1.5rem`) for section spacing. Prefer component role tokens when defined.
- **Typography:** use `--app-text-size-caption` for captions, `--app-text-size-meta` for metadata, `--app-text-size-body-sm` for dense rows, `--app-text-size-body` for reading text, `--app-text-size-ui` for controls, and `--app-text-size-panel-title` for panel headings.
- **Control heights:** use `--app-toolbar-control-size` for toolbar buttons and `--app-toolbar-row-height` for the full toolbar row. Use `--app-control-height-*` for other controls (for example `--app-control-height-sm` for dense preview controls) and `--app-tabbar-height` or `--app-statusbar-height` for shell bars.
- **Elevation:** use `--app-shadow-popup` for menus and popovers and `--app-shadow-lg` for floating dialogs.

## Stylesheets

App styles are standard CSS: Vue SFCs use `<style scoped>` and shared sheets in `app/assets/css/` are `.css`. Native CSS nesting is fine, with two Vue scoped-style rules: write `& :deep(...)` rather than a bare nested `:deep(...)`, and keep an at-rule that holds nested rules (such as the `html[data-shell-runtime='browser']` touch overrides) out of a rule that has no direct nested rule, or Vue adds the scope attribute twice. Browser touch overrides use `@media (max-width: 640px), (pointer: coarse)` and compact ones `@media (max-width: 640px), (pointer: coarse) and (max-height: 500px)`, each wrapping `html[data-shell-runtime='browser'] <selector>`.

## Shared interaction roles

- **Keyboard focus:** draw an inset ring inside clipped groups with `outline: none; box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);`, and keep a `2px solid Highlight` outline (offset `-2px`) in a nested `@media (forced-colors: active)` block so focus stays visible in forced-colors mode.
- **Selection:**
    - _Single-choice segments_ (including hidden-indicator radio groups and grouped `app-choice-toggle` buttons) use `--app-primary` with `--app-primary-fg`. Keep the contrasting keyboard outline inside the fill. Panel-scope tabs remain underlined.
    - _Supporting selection_ (visible-dot radios, chips, search option toggles) uses `--app-choice-selected-bg` and `--app-choice-selected-border`.
    - _Standalone toggles_ use `--app-control-active-bg` and an accent foreground. Mark a current row with a leading rule or an explicit check as well.
    - _Row hover_: `--app-sidebar-control-hover-bg`. Keep focus visible on selected rows.
- **Reduced motion:** reuse `AppSpinner` for loading indicators, add `motion-reduce:animate-none` to utility spin icons, and provide static indicators under `@media (prefers-reduced-motion: reduce)` for progress dots, skeletons, and focus highlights.
- **Directionality:** prefer logical CSS properties (`inset-inline-*`, `border-inline-*`, `padding-inline`, `margin-inline-*`) for chrome layout; keep document/canvas pointer coordinates physical.

## Shared components

- **`AppSegmentedControl` (`app/components/AppSegmentedControl.vue`):**
    - Default (`variant="group"`) presents mutually exclusive inline choices whose labels fit the available width (such as rotation, reading order, or despeckle level) on one continuous bordered surface using `--app-bg`, `--app-field-border`, and `--app-primary` for the selected cell. Use it to select a persistent value, and use buttons when reapplying a preset or running an action. Supports `ArrowLeft`/`ArrowRight`/`ArrowUp`/`ArrowDown`/`Home`/`End` keyboard navigation and RTL mirroring.
    - `variant="tabs"`: panel-edge scope switcher (such as Document vs Page scope). Uses an underline accent (`--app-primary`) so scope changes stay visually distinct from filled value segments inside the panel.
- **`AppSlider` (`app/components/AppSlider.vue`):** continuous numeric adjustments (opacity, stroke width, threshold). Pair with an aligned `font-variant-numeric: tabular-nums` readout (and step buttons when single-unit nudging is helpful).
- **Control primitives (`app/components/ui/`):** local components on the [reka-ui](https://reka-ui.com) headless primitives, styled with standard scoped CSS and `--app-*` tokens. Their styles sit in the `app-primitives` cascade layer (declared in `app/assets/css/reset.css`), so any component stylesheet overrides them without specificity contests. Each part carries a stable `data-slot` (`base`, `label`, `item`, `content`, `header`, `footer`, …) for styling from a caller with `:deep([data-slot='…'])`; portaled panels take `content-class`, `body-class` or `footer-class` with `:global()` rules.
    - `AppButton` (`color`, `variant`, `size`, `icon`, `trailing-icon`, `loading`, `square`, `block`), `AppIcon` (build-time bundle, see below), `AppBadge`, `AppKbd`, `AppAlert`.
    - `AppModal` (focus trap and return, Escape, `dismissible`, `fullscreen` task pages), `AppPopover`, `AppDropdownMenu` (groups, labels, separators, checkbox items, submenus, per-item `slot` templates), `AppCollapsible`.
    - `AppFormField` (label, hint, help, error wired to the control's `aria-describedby`), `AppInput`, `AppInputNumber`, `AppSelect`, `AppCheckbox`, `AppSwitch`, `AppRadioGroup`.
    - Use `AppSelect` when options or labels do not fit comfortably inline. Use `AppInputNumber` for bounded numeric entry (margins, deskew angle) with `tabular-nums` and explicit units. Use `AppCheckbox` for independent boolean options in inspector panels, and reserve `AppSwitch` for workspace-level capability toggles in Settings.
    - Use flat `AppRadioGroup` (`variant="table"`, `indicator="hidden"`, dynamic `:name` from `useId()`) for grouped radio choices without nested framing; hidden indicators take the `.app-choice--segment` selected surface.
    - Toasts go through `useToast()` (`add`, `update`, `remove`); `AppToaster` in `app.vue` renders the stack.
- **Icons:** `packages/icons` is a Nuxt module that validates every name listed under `icons.icons` in `nuxt.config.ts` against its `@iconify-json/*` collection when Nuxt loads and bundles only those icons, plus the `evb:` SVGs in `app/assets/icons`. `<AppIcon name="i-ph-x">` renders inline SVG painted with `currentColor`; an unlisted name fails the icon policy test.
- **Progress and activity (`AppProgressBar`, `AppSpinner`):** use `AppProgressBar` with `variant="inline"` inside dialogs, panels, or activity rows (pass `value` for determinate progress or `null` for indeterminate) and `variant="edge"` for a loading hairline along a surface's top edge. Use `AppSpinner` for compact inline loading indicators.
- **Toolbar and search chrome (`ToolbarButton`, `.app-toolbar-group`, `AppSearchInput`):** wrap joined toolbar controls in `.app-toolbar-group` with `ToolbarButton` (`variant="segmented"`). Use `AppSearchInput` when a filter input needs a reserved trailing action cluster without shifting text width.

## Inspector layout roles

Keep inspectors flat and understated like a desktop PDF editor by separating sections with hairlines rather than nesting cards inside cards. Canonical inspector classes live in `app/assets/css/main.css`.

- **`.app-inspector-section`:** top-level group inside an inspector (`12px` gap, `16px` vertical padding, hairline separators between adjacent sections).
- **`.app-inspector-title`:** section heading (`14px` semibold, sentence case). Prefer this over uppercase micro-kickers for main inspector groups.
- **`.app-inspector-note`:** secondary explanatory copy (`12px`, muted color) under a control or section.
- **`.app-inspector-row`:** two-column property row (`34%` label column + remainder control column, `12px` gap) that stacks into one column below `304px`. Always place `.app-inspector-row` inside an ancestor with `container-type: inline-size` (such as the inspector rail) so stacking responds to panel width rather than viewport width. Align numeric readouts with `font-variant-numeric: tabular-nums`.
- **`.app-disclosure`** is an `inline-flex` progressive disclosure trigger (paired with `UCollapsible` and a rotating caret icon) for secondary or advanced inspector subsections. Set width on the consumer when full-width layout is needed.

## Development control gallery

A compact, flat development-only gallery of the real shared controls lives at `app/dev/ControlGallery.vue` and is registered at `/_dev/controls` via `pages:extend` in `nuxt.config.ts` only when `nuxt.options.dev` is true (excluded from production routes and bundles).

To inspect controls in real light and dark styles without modifying saved user settings, `colorMode.preference`, or browser storage:

1. Start the dev server (`pnpm run dev:web` or `pnpm run dev:nuxt`).
2. Open `http://127.0.0.1:3235/_dev/controls` (optionally append `?theme=light` or `?theme=dark`).
3. Use the header Light/Dark switch to preview either theme; leaving the route restores the saved app theme.
