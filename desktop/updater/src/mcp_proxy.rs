//! The command lines of the app executable that only relay MCP messages. Another
//! program starts such a process, so it outlives the app, and it needs nothing
//! from the bundle once it runs.

use std::ffi::OsStr;

/// The argument of the native app.
pub const NATIVE_ARG: &str = "--mcp-proxy";
const LEGACY_SCRIPT: &str = "app.asar/scripts/evb-mcp-proxy.mjs";

/// The script that Electron wrote into MCP client configurations, as text.
pub fn is_legacy_script(argument: &OsStr) -> bool {
    argument.to_str().is_some_and(|script| {
        let script = script.replace('\\', "/");
        script
            .strip_suffix(LEGACY_SCRIPT)
            .is_some_and(|folder| folder.is_empty() || folder.ends_with('/'))
    })
}

/// Whether the arguments after the executable are those of a proxy.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn is_invocation(arguments: &[&OsStr]) -> bool {
    matches!(arguments, [argument]
        if *argument == OsStr::new(NATIVE_ARG) || is_legacy_script(argument))
}
