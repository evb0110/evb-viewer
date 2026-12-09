# EVB Viewer design-system roles and scales

Canonical tokens live in `app/assets/css/main.css`, and `stylelint.config.mjs` enforces token usage for app chrome (`evb/known-custom-properties`, `evb/chrome-values`, and `declaration-property-value-disallowed-list`).

## Preferred chrome scales

- **Spacing (`rem`):** use `--app-space-3xs` (`0.125rem`) and `--app-space-sm` (`0.25rem`) for tight gaps, `--app-space-lg` (`0.375rem`) and `--app-space-3xl` (`0.5rem`) for control padding, and `--app-space-9xl` (`0.75rem`), `--app-space-12xl` (`1rem`), or `--app-space-16xl` (`1.5rem`) for section spacing. Prefer component role tokens when defined.
- **Typography:** use `--app-text-size-caption` for captions, `--app-text-size-meta` for metadata, `--app-text-size-body-sm` for dense rows, `--app-text-size-body` for reading text, `--app-text-size-ui` for controls, and `--app-text-size-panel-title` for panel headings.
- **Control heights:** use `--app-toolbar-control-size` for toolbar buttons and `--app-toolbar-row-height` for the full toolbar row. Use `--app-control-height-*` for other controls (for example `--app-control-height-sm` for dense preview controls) and `--app-tabbar-height` or `--app-statusbar-height` for shell bars.
- **Elevation:** use `--shadow-popup` for overlay cards and popups.

## Shared interaction roles

- **Keyboard focus:** use `--app-toolbar-focus-ring` and the shared Sass mixins in `app/assets/css/_mixins.scss` (`@include app.focus-ring-inset` / `@include app.focus-ring-forced-colors`) so focus stays visible inside clipped groups and retains a `2px solid Highlight` outline under `@media (forced-colors: active)`.
- **Selection (neutral, no accent fills on pressed toggles):**
  - *Grouped choice* (segmented controls, radio cards/tables, search option toggles): `--app-choice-selected-bg` and `--app-choice-selected-border`. A `UButton` choice takes `class="app-choice-toggle"` with `color="neutral"`.
  - *Standalone toggle / current row*: `--app-control-active-bg` and `--app-control-active-border`.
  - *Row hover*: `--app-sidebar-control-hover-bg`. Keep focus visible on selected rows.
- **Reduced motion:** reuse `AppSpinner` for loading indicators, add `motion-reduce:animate-none` to utility spin icons, and provide static indicators under `@media (prefers-reduced-motion: reduce)` for progress dots, skeletons, and focus highlights.
- **Directionality:** prefer logical CSS properties (`inset-inline-*`, `border-inline-*`, `padding-inline`, `margin-inline-*`) for chrome layout; keep document/canvas pointer coordinates physical.
