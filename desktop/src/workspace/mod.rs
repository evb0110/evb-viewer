//! Windows, panes, tabs, tab transfer, linked views, recent and open positions, crash checkpoints, claim
//! and restore (M14, section 7.1).
//!
//! - `layout` and `model`: one window's split tree, panes and tabs.
//! - `navigation`: each tab's Back and Forward (A10, A11).
//! - `document`: one open document shared by its views, its edits and crash drafts.
//! - `checkpoint`: the old app's `workspaces/<window>.json`, and the start-up claim.
//! - `last_session`: normal-quit open tabs offered on the next clean Start page.
//! - `recent`: recent files and reading positions.
//! - `window`: the window root, tab strips, splits, the close handshake and tab transfer.
//! - `tab_menu`: a tab's context menu commands.
//! - `session`: the owner across windows, start-up restore, activation, quit and the updater's hooks.
pub mod actions;
pub mod checkpoint;
pub mod close;
pub mod document;
pub mod last_session;
pub mod layout;
pub mod model;
pub mod navigation;
pub mod recent;
pub mod session;
pub mod tab_menu;
pub mod window;
