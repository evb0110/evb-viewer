# GPUI macOS menu backport

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_macos 0.3.0](https://crates.io/crates/gpui_platform_macos/0.3.0)
(SHA-256 `c824aeadb7d718d6407c7cb61912844a89e948085419446b641af737657d3afd`).

Only `src/platform.rs` differs. It backports the action tables and tests from
[GPUI #761](https://github.com/zed-industries/gpui/pull/761) for
[issue #760](https://github.com/zed-industries/gpui/issues/760), including the
[reserved AppKit tag range and unknown-tag handling](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/crates/gpui_platform_macos/src/platform.rs).
Validation uses the 0.3 boolean callback. Rebuilding one menu releases its old
actions while preserving the other menu's commands. Remove the patch and the
local notice entry when the pinned release contains these changes.
