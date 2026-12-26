//! Linux default-app queries and registration via `xdg-mime` with GLib (`gio mime`) fallback.

use super::{
    MakeDefaultOutcome,
    transfer::{self, TransferOutcome},
};
use crate::assistant::providers::executable;
use crate::bounded_command;
use crate::shell::settings::DefaultFileTypes;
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

pub(super) const ALL_TYPES: DefaultFileTypes = DefaultFileTypes {
    pdf: true,
    djvu: true,
    djvu_multipage: true,
    djv: false,
};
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum MimeQuery {
    Handler(String),
    Empty,
    Failed,
}

fn run_mime_cmd(program: &str, args: &[&str], c_locale: bool) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if c_locale {
        cmd.env("LC_ALL", "C").env("LANGUAGE", "C");
    }
    let out = bounded_command::output(&mut cmd, COMMAND_TIMEOUT)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{program} failed ({}): {}",
            out.status,
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn query_gio_handler(mime: &str) -> Option<Option<String>> {
    let text = run_mime_cmd("gio", &["mime", mime], true).ok()?;
    Some(parse_gio_mime_default(&text, mime).map(str::to_owned))
}

fn query_mime_handler(mime: &str) -> MimeQuery {
    let own = desktop_id();
    let (xdg_ok, xdg_handler) = match run_mime_cmd("xdg-mime", &["query", "default", mime], false) {
        Ok(stdout) => {
            let trimmed = stdout.trim().to_owned();
            (true, (!trimmed.is_empty()).then_some(trimmed))
        }
        Err(_) => (false, None),
    };
    if let Some(handler) = xdg_handler {
        if handler != own
            && let Some(Some(gio)) = query_gio_handler(mime)
            && gio == own
        {
            return MimeQuery::Handler(gio);
        }
        return MimeQuery::Handler(handler);
    }
    match query_gio_handler(mime) {
        Some(Some(gio)) => MimeQuery::Handler(gio),
        _ if xdg_ok => MimeQuery::Empty,
        _ => MimeQuery::Failed,
    }
}

fn query_mime_known(mime: &str) -> Option<String> {
    let xdg = run_mime_cmd("xdg-mime", &["query", "default", mime], false)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    transfer::resolve_linux_mime_choice(xdg, || query_gio_handler(mime).flatten())
}

fn next_desktop_installed() -> bool {
    let path_env = env::var_os("PATH");
    xdg_application_dirs().into_iter().any(|dir| {
        let Ok(contents) = fs::read_to_string(dir.join(transfer::NEXT_DESKTOP_ID)) else {
            return false;
        };
        let Some(exec) = parse_desktop_exec(&contents) else {
            return false;
        };
        let p = Path::new(&exec);
        if p.is_absolute() {
            executable(p)
        } else {
            p.components().count() == 1
                && path_env.as_deref().is_some_and(|raw| {
                    env::split_paths(raw)
                        .map(|d| d.join(p))
                        .any(|c| c.is_absolute() && executable(&c))
                })
        }
    })
}

pub(super) fn status() -> Option<DefaultFileTypes> {
    find_installed_desktop_entry(env::current_exe().ok().as_deref())?;
    let own = desktop_id();
    let mut results = [false; 3];
    for (idx, &mime) in MIME_TYPES.iter().enumerate() {
        match query_mime_handler(mime) {
            MimeQuery::Handler(h) => results[idx] = h == own,
            MimeQuery::Empty => results[idx] = false,
            MimeQuery::Failed => {
                crate::app_log::warn(&format!("cannot query default app for {mime}"));
                return None;
            }
        }
    }
    Some(DefaultFileTypes {
        pdf: results[0],
        djvu: results[1],
        djvu_multipage: results[2],
        djv: false,
    })
}

fn make_default_for_mimes(mimes: &[&str]) -> Result<MakeDefaultOutcome, String> {
    let own = desktop_id();
    if find_installed_desktop_entry(env::current_exe().ok().as_deref()).is_none() {
        return Err(format!("{own} is not installed"));
    }
    if mimes.is_empty() {
        return Ok(MakeDefaultOutcome::Done);
    }
    let mut args = vec!["default", own.as_str()];
    args.extend_from_slice(mimes);
    run_mime_cmd("xdg-mime", &args, false)?;
    for &mime in mimes {
        let is_own = || matches!(query_mime_handler(mime), MimeQuery::Handler(h) if h == own);
        if !is_own() && (run_mime_cmd("gio", &["mime", mime, &own], true).is_err() || !is_own()) {
            return Err(format!("Default handler for {mime} was not updated"));
        }
    }
    Ok(MakeDefaultOutcome::Done)
}

pub(super) fn make_default() -> Result<MakeDefaultOutcome, String> {
    make_default_for_mimes(MIME_TYPES)
}

pub(super) fn set_default_for_transfer(
    due: DefaultFileTypes,
) -> Result<MakeDefaultOutcome, String> {
    let mimes: Vec<&str> = transfer::LINUX_MIME_SLOTS
        .iter()
        .filter(|(_, slot)| slot.in_set(due))
        .map(|&(mime, _)| mime)
        .collect();
    make_default_for_mimes(&mimes)
}

pub(super) fn transfer_from_next(
    has_receipt: bool,
    _next_exists: bool,
    settled: DefaultFileTypes,
    next_observed: DefaultFileTypes,
) -> TransferOutcome {
    if !has_receipt || find_installed_desktop_entry(env::current_exe().ok().as_deref()).is_none() {
        return TransferOutcome::default();
    }
    transfer::run_linux_transfer(
        &desktop_id(),
        settled,
        next_desktop_installed(),
        next_observed,
        query_mime_known,
        |d, m| run_mime_cmd("xdg-mime", &["default", d, m], false).map(|_| ()),
        |d, m| run_mime_cmd("gio", &["mime", m, d], true).map(|_| ()),
    )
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
