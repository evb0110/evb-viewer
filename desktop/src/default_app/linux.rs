//! Linux default-app queries and registration via `xdg-mime` with GLib (`gio mime`) fallback.

use super::{
    MakeDefaultOutcome, Status,
    transfer::{
        ClickOutcome, DueTypes, FileKind, LiveHandler, ToolQuery, apply_linux_entry,
        apply_per_entry, classify_linux_handler, probe_due_entries,
    },
};
use crate::assistant::providers::executable;
use crate::bounded_command;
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
const TAKEOVER_ENTRIES: &[(&str, FileKind)] = &[
    ("application/pdf", FileKind::Pdf),
    ("image/vnd.djvu", FileKind::Djvu),
    ("image/vnd.djvu+multipage", FileKind::Djvu),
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

/// Whether the program of an `Exec=` line is this very file. The desktop looks
/// a bare name up in `path`, which may hold another copy of the app first.
fn exec_matches_current_exe(exec: &str, current_exe: &Path, path: Option<&OsStr>) -> bool {
    let exec = Path::new(exec);
    let program = if exec.is_absolute() {
        Some(exec.to_path_buf())
    } else if exec.components().count() == 1 {
        path.and_then(|path| {
            env::split_paths(path)
                .map(|dir| dir.join(exec))
                .find(|program| program.is_absolute() && executable(program))
        })
    } else {
        None
    };
    program.is_some_and(|program| {
        program == current_exe
            || matches!(
                (fs::canonicalize(program), fs::canonicalize(current_exe)),
                (Ok(a), Ok(b)) if a == b
            )
    })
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
            && !exec_matches_current_exe(&exec, exe, env::var_os("PATH").as_deref())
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
    let output = bounded_command::output(&mut cmd, COMMAND_TIMEOUT)?;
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
    if let Ok(gio_out) = bounded_command::output(&mut gio, COMMAND_TIMEOUT)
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
    let output = bounded_command::output(&mut cmd, COMMAND_TIMEOUT)?;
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

fn next_desktop_id() -> String {
    format!("{}.desktop", Identity::Next.package_name())
}

fn command_in_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .any(|candidate| candidate.is_absolute() && executable(&candidate))
    })
}

fn next_desktop_entry_installed() -> bool {
    let id = next_desktop_id();
    let path_env = env::var_os("PATH");
    for dir in xdg_application_dirs() {
        let candidate = dir.join(&id);
        if !candidate.is_file() {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&candidate) else {
            return false;
        };
        let Some(exec) = parse_desktop_exec(&contents) else {
            return false;
        };
        let exec_path = Path::new(&exec);
        if exec_path.is_absolute() {
            return executable(exec_path);
        }
        if exec_path.components().count() == 1 {
            return path_env.as_deref().is_some_and(|paths| {
                env::split_paths(paths)
                    .map(|d| d.join(exec_path))
                    .any(|p| p.is_absolute() && executable(&p))
            });
        }
        return false;
    }
    false
}

fn probe_mime(mime: &str) -> LiveHandler {
    let mut xdg_cmd = Command::new("xdg-mime");
    xdg_cmd.args(["query", "default", mime]);
    let xdg = match bounded_command::output(&mut xdg_cmd, COMMAND_TIMEOUT) {
        Ok(out) if out.status.success() => {
            ToolQuery::Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }
        _ => ToolQuery::Failed,
    };
    let gio = if !command_in_path("gio") {
        ToolQuery::NotFound
    } else {
        let mut gio_cmd = Command::new("gio");
        gio_cmd
            .args(["mime", mime])
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C");
        match bounded_command::output(&mut gio_cmd, COMMAND_TIMEOUT) {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                match parse_gio_mime_default(&text, mime) {
                    Some(handler) => ToolQuery::Ok(handler.to_owned()),
                    None => ToolQuery::Failed,
                }
            }
            _ => ToolQuery::Failed,
        }
    };
    classify_linux_handler(xdg, gio, &next_desktop_id(), next_desktop_entry_installed())
}

fn run_xdg_default(mime: &str) -> Result<(), String> {
    let mut cmd = Command::new("xdg-mime");
    cmd.arg("default").arg(desktop_id()).arg(mime);
    let output = bounded_command::output(&mut cmd, COMMAND_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "xdg-mime default failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

fn run_gio_default(mime: &str) -> Result<(), String> {
    let mut cmd = Command::new("gio");
    cmd.args(["mime", mime])
        .arg(desktop_id())
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C");
    let output = bounded_command::output(&mut cmd, COMMAND_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "gio mime failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

pub(super) fn probe_takeover() -> Option<DueTypes> {
    let current_exe = env::current_exe().ok();
    find_installed_desktop_entry(current_exe.as_deref())?;
    Some(probe_due_entries(TAKEOVER_ENTRIES, probe_mime))
}

pub(super) fn apply_takeover(due: DueTypes) -> ClickOutcome {
    let current_exe = env::current_exe().ok();
    if find_installed_desktop_entry(current_exe.as_deref()).is_none() {
        return ClickOutcome::NotCompleted;
    }
    apply_per_entry(TAKEOVER_ENTRIES, due, probe_mime, |mime| {
        apply_linux_entry(mime, probe_mime, run_xdg_default, run_gio_default, |m| {
            query_mime_is_default(m).unwrap_or(false)
        })
    })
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
    fn a_bare_program_name_is_the_first_one_in_path() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            dir
        };
        let copy = |dir: &Path, mode| {
            let file = dir.join("evb-viewer");
            fs::write(&file, "").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            file
        };
        let [own, bin, other, notes, empty] = ["own", "bin", "other", "notes", "empty"].map(dir);
        let exe = copy(&own, 0o755);
        symlink(&exe, bin.join("evb-viewer")).unwrap();
        copy(&other, 0o755);
        copy(&notes, 0o644);
        let matches = |exec: &str, dirs: &[&PathBuf]| {
            let path = env::join_paths(dirs).unwrap();
            exec_matches_current_exe(exec, &exe, Some(&path))
        };
        assert!(matches("evb-viewer", &[&empty, &notes, &bin, &other]));
        assert!(!matches("evb-viewer", &[&other, &bin]), "another copy");
        assert!(!matches("evb-viewer", &[&empty]), "not in PATH");
        assert!(!exec_matches_current_exe("evb-viewer", &exe, None));
        assert!(!matches("own/evb-viewer", &[&root.path().to_path_buf()]));
        assert!(matches(bin.join("evb-viewer").to_str().unwrap(), &[]));
        assert!(!matches(other.join("evb-viewer").to_str().unwrap(), &[]));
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
