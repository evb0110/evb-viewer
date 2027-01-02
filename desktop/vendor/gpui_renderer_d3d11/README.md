# GPUI Direct3D 11 renderer patch

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_renderer_d3d11 0.3.0](https://crates.io/crates/gpui_renderer_d3d11/0.3.0)
(SHA-256 `45d177a9bb51b2ce8ec40209b89bee463d9571e4cb6844546ee8455512e07447`).

**Drawing without the graphics driver (EVB Viewer).** GPUI already ends at
Windows' software adapter when no driver makes a device. `src/software.rs`
adds the step for a driver that makes one and then fails: a window that
cannot be created or recovered with it, or two lost devices within five
minutes. One loss counts once, however many tries its replacement takes. The
driver is then given up for the rest of the process, every window moves to
one software device, and the app hears it once through `on_driver_failure`.
`draw_in_software` starts that way, `on_adapter_driver` reports the hardware
adapter `get_adapter` selects, `on_first_present` fires once after the first
present succeeds, and `driver_versions` lists hardware adapter drivers without
creating a device. A window that cannot be recovered keeps
its place and is tried again; before, it ended the app. `simulate` imitates
these failures, and one of every device, for a drill.

Run `cargo test --locked -p evb-desktop --bin evb-viewer-next -- teardown graphics`
from `desktop/` on Windows. Remove the patch, and its local notice entry,
when the pinned release contains it.
