# evb-ui

EVB Viewer's Rust UI framework sits on GPUI. A control knows how to draw
itself and respond to input. The application supplies the words, current
value and action. A switch can show a preference without knowing how to
save it.

## Try a control

From `desktop/`, open the [gallery](examples/gallery.rs).

```sh
cargo run -p evb-ui --example gallery
```

Tab through the controls and compare their focused, pressed and disabled
states. Here is one of the bars from the gallery's `progress()` function.

```rust
use evb_ui::progress_bar::{ProgressBar, ProgressBarVariant};

fn progress(at: usize, value: Option<f32>) -> ProgressBar {
    ProgressBar::new(("progress", at), "Progress")
        .variant(ProgressBarVariant::Inline)
        .value(value)
}
```

Add `progress(0, Some(0.4))` as a child of a GPUI element. Pass `None`
while the total is unknown. Keep the ID stable across frames.

## What is here

- Buttons, icon buttons, switches, checkboxes, segmented controls, disclosure
  arrows, choice rows, radio groups and cards, badges, swatches and progress bars.
- [Text fields](src/field.rs), [search and framed inputs](src/search_field.rs),
  and [numeric stepper fields](src/number_field.rs) with locale-aware decimal
  formatting and keyboard stepping.
- Panel rows and columns, scrollbars, draggable rows, panel dividers
  (`Sash`), resize handles, selection, tooltips and overlay tracking.
- [Look](src/look.rs), theme, contrast, design tokens, text layout, motion,
  keyboard focus, [the step that stays inside a layer](src/step.rs),
  [press actions](src/press.rs) and [control states](src/state.rs).
  A menu trigger stays gray while open. A selected tool stays blue.

## One component for one thing

Use the same scrollbar for a list and a page canvas. The caller owns the
offset. The scrollbar sizes, draws and moves the thumb. Extend the component
and show the new case in the gallery when a feature needs more.

In the Viewer, [Clippy](../../clippy.toml) flags listed GPUI methods and
types in feature code, including custom scrolling, hover styles, focus rings
and cursors. Its messages point to the shared implementation. It cannot
detect every duplicate design. Keep existing `to move:` exceptions temporary
and reserve `document:` for page content.

## Using it in another GPUI app

[Cargo.toml](Cargo.toml) disables publishing. Use a path dependency and a
compatible GPUI version. The gallery shows how to install `Look` as a global
and provide named SVGs through `AssetSource`. Supply fonts and localized
labels too. The [desktop workspace](../../Cargo.toml) patches platform crates.
Another workspace does not inherit those patches.

[Viewer UI](../../src/ui/) still owns dialogs, menus, popovers, sliders,
selects, color pickers and toasts. Their reusable parts can move here once
they no longer depend on Viewer settings or window services. The crate alone
cannot provide a complete Viewer window.
