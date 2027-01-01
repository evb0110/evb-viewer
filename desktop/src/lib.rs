//! Application services shared by the window owner and window-free commands.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod bounded_command;
pub mod updates;
pub mod version;
pub mod worker;
