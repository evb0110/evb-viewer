# AccessKit AT-SPI patches

This is the source and normalized Cargo manifest of
[accesskit_atspi_common 0.19.1](https://crates.io/crates/accesskit_atspi_common/0.19.1)
(SHA-256 `023da0e5097f46df7092d5280b02efb9bbf8d93298daeced42652463e357d636`), used under the
Apache 2.0 license. GPUI 0.3.0 pins AccessKit 0.24, so the later releases with the fix do not fit.

`src/node.rs` carries two patches.

**Disabled controls.** Backports
[AccessKit #788](https://github.com/AccessKit/accesskit/issues/788), released in 0.21.0. A disabled
button, tab or menu item was reported as enabled and sensitive, because only roles that can be
read-only were checked. Beyond upstream, read-only and disabled are reported independently: a
disabled text field is not editable, and a read-only one that can be used is enabled and sensitive.

**Heading levels.** A node's level becomes the `level` object attribute that screen readers read.
Upstream does not send it. Without it every heading has the same rank.

`ui::atspi_tests` in the app covers both on Linux. Remove the crate and its notice entry when GPUI
uses a release with both.
