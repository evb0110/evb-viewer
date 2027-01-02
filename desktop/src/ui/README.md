# Viewer UI

Feature code imports controls through `crate::ui`. [mod.rs](mod.rs)
re-exports [evb-ui](../../crates/evb-ui/) and connects GPUI and
`gpui_component` to the Viewer. Start in the crate for shared controls.
Keep application settings, commands and window integration here.

## Set up a window

- Install `Settings` before `ui::install(cx)`, including in GPUI tests.
  `sync` updates the global `Look` and component theme when settings change.
  Use `Look::of(cx).scale(window)` for controls and `self.ui_scale(cx)`
  where the Viewer has no window at hand.
- Wrap the workspace in `ui::root`. Use `ui::content::<V>(&root)` to get its
  view. Installation removes window-wide library bindings so workspace
  shortcuts stay with the app.
- Pass translated labels from the caller. `ui::Assets` serves Phosphor icons
  from [the icon registry](../shell/icons.rs). Give icon buttons a label
  for the accessible name and tooltip.
- Use the Viewer's `Field` for text entry and anchored popovers for choices.
  The library input and native menu pull in a DLL excluded by the
  [Windows policy](../../scripts/windows-dll-policy.mjs).

## Handle input and focus

- Keep stateful controls in entities. Observe changes for live previews and
  commit once on release or confirmation. See [slider.rs](slider.rs) and
  [number_field.rs](../../crates/evb-ui/src/number_field.rs).
- Mount `ui::menu_layer` once at the window root. Keep icons consistent
  within a menu section. Put the check on the trailing side of a checked row.
- Build [dialogs](dialog.rs) from caller state. If the caller handles
  navigation, use `.keyboard(false)` and `.selected(..)`. Mark the active
  control with `.active(true)` so a screen reader can follow it. Restore
  focus on dismissal.
- Wire activation through `.on_click(..)` so keyboard and accessibility
  actions work. Avoid handling the same Enter or Space press twice.
  Use `.keeps_press_keys()` inside a form that handles Enter itself.
- Put [spoken messages](../shell/status.rs) on the text alone. Children
  inherit the live setting. Use `Voice::Quiet` for progress and counters.

## Verify a change

Draw a fresh frame before simulating keys so the dispatch tree is current.
See the [menu tests](menu.rs) and [screen accessibility tests](../viewport/controls/a11y_tests.rs).
Check pointer and keyboard activation, focus return, accessible names and
light and dark themes with real input.
