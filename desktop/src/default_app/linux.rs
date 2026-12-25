//! Linux default-app queries and registration via `xdg-mime` with GLib (`gio mime`) fallback.

use super::{MakeDefaultOutcome, Status, run_command_with_timeout};
use crate::version::Identity;
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// The desktop entry electron-builder names after the package.
fn desktop_id() -> String {
    format!("{}.desktop", Identity::THIS_BUILD.package_name())
}

const MIME_TYPES: &[&str] = &[
    "application/pdf",
    "image/vnd.djvu",
    "image/vnd.djvu+multipage",
];
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local").join("share")));
    if let Some(home) = data_home {
        dirs.push(home.join("applications"));
    }
    let data_dirs = env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty());
    if let Some(raw) = data_dirs {
        for dir in env::split_paths(&raw) {
            if !dir.as_os_str().is_empty() {
                dirs.push(dir.join("applications"));
            }
        }
    } else {
        dirs.push(PathBuf::from("/usr/local/share/applications"));
        dirs.push(PathBuf::from("/usr/share/applications"));
    }
    dirs
}

/// Extracts the executable path/command from the `[Desktop Entry]` `Exec=` field.
fn parse_desktop_exec(contents: &str) -> Option<String> {
    let mut in_entry = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some(value) = line.strip_prefix("Exec=") else {
            continue;
        };
        let value = value.trim_start();
        if let Some(rest) = value.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some(escaped) = chars.next() {
                            out.push(escaped);
                        }
                    }
                    '"' => return (!out.is_empty()).then_some(out),
                    _ => out.push(ch),
                }
            }
            return (!out.is_empty()).then_some(out);
        }
        let token = value.split_whitespace().next().unwrap_or_default();
        return (!token.is_empty()).then(|| token.to_owned());
    }
    None
}

fn exec_matches_current_exe(exec: &str, current_exe: &Path) -> bool {
    let exec_path = Path::new(exec);
    if exec_path.is_absolute() {
        if exec_path == current_exe {
            return true;
        }
        return match (fs::canonicalize(exec_path), fs::canonicalize(current_exe)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
    }
    current_exe.file_name() == Some(OsStr::new(exec))
}

fn find_installed_desktop_entry(current_exe: Option<&Path>) -> Option<PathBuf> {
    for dir in xdg_application_dirs() {
        let candidate = dir.join(desktop_id());
        if !candidate.is_file() {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&candidate) else {
            return None;
        };
        let exec = parse_desktop_exec(&contents)?;
        if let Some(exe) = current_exe
            && !exec_matches_current_exe(&exec, exe)
        {
            return None;
        }
        return Some(candidate);
    }
    None
}

/// Parses `gio mime <type>` first line under `LC_ALL=C` / `C.UTF-8`, handling both
/// ASCII quotes (`'...'`) and Unicode curly quotes (`“...”`).
fn parse_gio_mime_default<'a>(stdout: &'a str, mime: &str) -> Option<&'a str> {
    let first_line = stdout.lines().next()?.trim();
    let rest = first_line.strip_prefix("Default application for ")?;
    for (open, close) in [("'", "'"), ("\u{201c}", "\u{201d}"), ("\"", "\"")] {
        let prefix = format!("{open}{mime}{close}: ");
        if let Some(handler) = rest.strip_prefix(&prefix) {
            let trimmed = handler.trim();
            return (!trimmed.is_empty()).then_some(trimmed);
        }
    }
    None
}

fn query_mime_is_default(mime: &str) -> Result<bool, String> {
    let mut cmd = Command::new("xdg-mime");
    cmd.args(["query", "default", mime]);
    let output = run_command_with_timeout(&mut cmd, COMMAND_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "xdg-mime query default {mime} failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    let handler = String::from_utf8_lossy(&output.stdout);
    if handler.trim() == desktop_id() {
        return Ok(true);
    }
    // Some xdg-utils versions misread quoted Exec paths containing spaces.
    // Ask GLib before treating a non-matching xdg-mime answer as not-default.
    let mut gio = Command::new("gio");
    gio.args(["mime", mime])
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C");
    if let Ok(gio_out) = run_command_with_timeout(&mut gio, COMMAND_TIMEOUT)
        && gio_out.status.success()
    {
        let gio_text = String::from_utf8_lossy(&gio_out.stdout);
        if parse_gio_mime_default(&gio_text, mime) == Some(desktop_id().as_str()) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn status() -> Status {
    let current_exe = env::current_exe().ok();
    if find_installed_desktop_entry(current_exe.as_deref()).is_none() {
        return Status::Unknown;
    }
    for &mime in MIME_TYPES {
        match query_mime_is_default(mime) {
            Ok(true) => {}
            Ok(false) => return Status::NotDefault,
            Err(error) => {
                crate::app_log::warn(&format!("cannot query default app for {mime}: {error}"));
                return Status::Unknown;
            }
        }
    }
    Status::Default
}

pub(super) fn make_default() -> Result<MakeDefaultOutcome, String> {
    let current_exe = env::current_exe().ok();
    if find_installed_desktop_entry(current_exe.as_deref()).is_none() {
        return Err(format!("{} is not installed", desktop_id()));
    }
    let mut cmd = Command::new("xdg-mime");
    cmd.arg("default").arg(desktop_id()).args(MIME_TYPES);
    let output = run_command_with_timeout(&mut cmd, COMMAND_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "xdg-mime default failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    for &mime in MIME_TYPES {
        if !query_mime_is_default(mime)? {
            return Err(format!("Default handler for {mime} was not updated"));
        }
    }
    Ok(MakeDefaultOutcome::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_desktop_exec_paths() {
        let quoted = "[Desktop Entry]\nName=EVB Viewer Next\nExec=\"/opt/EVB Viewer Next/evb-viewer-next\" %U\n";
        assert_eq!(
            parse_desktop_exec(quoted).as_deref(),
            Some("/opt/EVB Viewer Next/evb-viewer-next")
        );
        let unquoted = "[Desktop Entry]\nExec=/usr/bin/evb-viewer-next %U\n";
        assert_eq!(
            parse_desktop_exec(unquoted).as_deref(),
            Some("/usr/bin/evb-viewer-next")
        );
    }

    #[test]
    fn parses_gio_mime_default_with_ascii_and_curly_quotes() {
        assert_eq!(
            parse_gio_mime_default(
                "Default application for 'application/pdf': evb-viewer-next.desktop\nRegistered applications:\n",
                "application/pdf"
            ),
            Some("evb-viewer-next.desktop")
        );
        assert_eq!(
            parse_gio_mime_default(
                "Default application for \u{201c}image/vnd.djvu\u{201d}: evb-viewer-next.desktop\n",
                "image/vnd.djvu"
            ),
            Some("evb-viewer-next.desktop")
        );
        assert_eq!(
            parse_gio_mime_default(
                "No default applications for 'image/vnd.djvu'\n",
                "image/vnd.djvu"
            ),
            None
        );
    }
}
