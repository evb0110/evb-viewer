# GPUI X11 visual backport

This is the source, normalized Cargo manifest and Apache 2.0 license from
[gpui_platform_linux 0.3.0](https://crates.io/crates/gpui_platform_linux/0.3.0)
(SHA-256 `661f1ddbc3dd778f083f4bdffc931dfc13ad02c6d4c1b6b434c4b85dbcf12f51`).

`Cargo.toml` adds the local `evb-pointer` dependency shared with the viewer.

`src/linux/x11/client.rs` and `src/linux/x11/window.rs` backport
[GPUI #848](https://github.com/zed-industries/gpui/pull/848) at
[`6799e114`](https://github.com/zed-industries/gpui/commit/6799e114edf963c2df89bc534af7f92ad6e17c5b),
including its visual selection test in a new test module for 0.3.0.
On X11 without a compositing manager, prefer an opaque visual so Mesa
23.2 lavapipe can present the window. Keep the transparent visual when the
screen has a compositing manager. This does not address the composited case
in [GPUI #192](https://github.com/zed-industries/gpui/issues/192).

Remove this patch and the local notice entry when the pinned release contains
the fix.
