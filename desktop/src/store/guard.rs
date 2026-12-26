//! No write to a live profile (M12, D12). The native store opens a root for writing only outside every
//! folder where an installed EVB Viewer keeps its state: the Electron user-data folders of the shipping and
//! development identities, the per-user app state folder that holds their document stores
//! (`packages/node-runtime/appTempNamespace.ts`), and the temp-folder namespaces of earlier releases.
//! Copies of a profile made elsewhere are writable; reading a live profile is `--inspect-profile`'s job.

use std::path::{Component, Path, PathBuf};

const USER_DATA_NAMES: &[&str] = &["EVB Viewer", "EVB Viewer Dev"];
const APP_STATE_NAME: &str = "evb-viewer-state";
const LEGACY_TEMP_PREFIX: &str = "evb-viewer";

pub struct Environment {
    pub home: Option<PathBuf>,
    pub var: fn(&str) -> Option<String>,
    pub temp: PathBuf,
}

impl Environment {
    pub fn current() -> Self {
        Self {
            home: std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from),
            var: |key| {
                std::env::var(key)
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            },
            temp: std::env::temp_dir(),
        }
    }
}

/// Resolve both roots together so the import guard and installed launch
/// cannot disagree about the platform's state directory.
fn roots(env: &Environment) -> (Option<PathBuf>, Option<PathBuf>) {
    let var = |key: &str| (env.var)(key).map(PathBuf::from);
    let home = |rest: &[&str]| {
        env.home
            .as_ref()
            .map(|home| rest.iter().fold(home.clone(), |path, part| path.join(part)))
    };
    let (user_data, app_state) = if cfg!(windows) {
        (
            var("APPDATA").or_else(|| home(&["AppData", "Roaming"])),
            var("LOCALAPPDATA").or_else(|| home(&["AppData", "Local"])),
        )
    } else if cfg!(target_vendor = "apple") {
        let support = home(&["Library", "Application Support"]);
        (support.clone(), support)
    } else {
        (
            var("XDG_CONFIG_HOME")
                .filter(|path| path.is_absolute())
                .or_else(|| home(&[".config"])),
            var("XDG_STATE_HOME")
                .filter(|path| path.is_absolute())
                .or_else(|| home(&[".local", "state"])),
        )
    };
    (user_data, app_state.map(|dir| dir.join(APP_STATE_NAME)))
}

pub(super) fn installed_state(env: &Environment) -> Option<PathBuf> {
    // The state folder can lie behind a link, as `/home` does on some systems.
    roots(env)
        .1
        .filter(|path| path.is_absolute())
        .map(|path| super::fsio::resolve_linked_directory(path.clone()).unwrap_or(path))
}

/// The shipping Stable Electron profile directory on this system, when resolvable.
pub fn stable_user_data(env: &Environment) -> Option<PathBuf> {
    roots(env)
        .0
        .filter(|path| path.is_absolute())
        .map(|dir| dir.join(USER_DATA_NAMES[0]))
}

/// Every folder an installed EVB Viewer may hold live state in, on this system.
pub fn live_roots(env: &Environment) -> Vec<PathBuf> {
    let var = |key: &str| (env.var)(key).map(PathBuf::from);
    let (user_data, app_state) = roots(env);
    let mut roots = Vec::new();
    if let Some(user_data) = user_data {
        roots.extend(USER_DATA_NAMES.iter().map(|name| user_data.join(name)));
    }
    roots.extend(app_state);
    roots.extend(var("EVB_APP_STATE_DIR"));
    roots.extend(var("EVB_AUTOMATION_USER_DATA_DIR"));
    roots
}

/// The absolute, resolved form of `path`, resolving as much of it as exists.
fn resolved(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return rest.iter().rev().fold(real, |path, part| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

fn folded(path: &Path) -> Vec<String> {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| {
            let text = component.as_os_str().to_string_lossy();
            if cfg!(any(windows, target_vendor = "apple")) {
                text.to_lowercase()
            } else {
                text.into_owned()
            }
        })
        .collect()
}

fn inside(path: &[String], root: &[String]) -> bool {
    path.len() >= root.len() && path[..root.len()] == *root
}

/// User-chosen output files must also stay outside the running native app's own state. The folder of
/// the user's whiteboards lies there too: what is made of a drawing may lie beside it, but never in the
/// place of one, which can be open with strokes that are not saved.
pub(crate) fn reserved_for_output(path: &Path, store: &Path) -> std::io::Result<bool> {
    let target = folded(&resolved(path));
    if inside(&target, &folded(&resolved(store))) {
        return Ok(true);
    }
    let profile = crate::application::profile_root()?;
    // Resolved, so that a link inside the folder leads to no other part of the profile.
    let boards = folded(&resolved(&profile))
        .into_iter()
        .chain(folded(Path::new(
            crate::whiteboard::WHITEBOARD_DIRECTORY_NAME,
        )));
    let boards: Vec<_> = boards.collect();
    if target.len() == boards.len() + 1 && inside(&target, &boards) {
        if replaces_whiteboard(&resolved(path))? {
            return Err(std::io::Error::other(WhiteboardRefusal));
        }
        return Ok(false);
    }
    Ok(inside(&target, &folded(&resolved(&profile)))
        || live_root_of(path, &Environment::current()).is_some())
}

#[derive(Debug)]
struct WhiteboardRefusal;

impl std::fmt::Display for WhiteboardRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("An output cannot take the place or the name of a whiteboard")
    }
}

impl std::error::Error for WhiteboardRefusal {}

pub(crate) fn is_whiteboard_refusal(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<WhiteboardRefusal>())
}

/// Whether `target`, resolved and directly in the folder of the whiteboards, has the name of a whiteboard,
/// free or not, or is one under another name. A file whose identity the volume does not tell counts as one.
fn replaces_whiteboard(target: &Path) -> std::io::Result<bool> {
    use crate::{store::witness, whiteboard::has_whiteboard_name};
    if has_whiteboard_name(target) {
        return Ok(true);
    }
    let Some(own) = witness::path_stat(target)? else {
        return Ok(false);
    };
    if own.ino == 0 {
        return Ok(true);
    }
    for entry in std::fs::read_dir(target.parent().unwrap_or(target))? {
        let path = entry?.path();
        if has_whiteboard_name(&path)
            && let Some(board) = witness::path_stat(&path)?
            && (board.dev, board.ino) == (own.dev, own.ino)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The live folder `root` lies in, if any.
pub fn live_root_of(root: &Path, env: &Environment) -> Option<PathBuf> {
    let target = folded(&resolved(root));
    if let Some(found) = live_roots(env)
        .into_iter()
        .find(|live| inside(&target, &folded(&resolved(live))))
    {
        return Some(found);
    }
    let temp = folded(&resolved(&env.temp));
    let name = target.get(temp.len())?;
    (inside(&target, &temp) && name.starts_with(LEGACY_TEMP_PREFIX))
        .then(|| resolved(&env.temp).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path, temp: &Path) -> Environment {
        Environment {
            home: Some(home.to_path_buf()),
            var: |_| None,
            temp: temp.to_path_buf(),
        }
    }

    #[test]
    fn refuses_the_folders_of_an_installed_app_and_nothing_beside_them() {
        let scratch = crate::store::testing::scratch("guard");
        let (home, temp) = (scratch.join("home"), scratch.join("tmp"));
        let env = env(&home, &temp);
        let live = live_roots(&env);
        assert!(!live.is_empty());
        for root in &live {
            assert!(live_root_of(&root.join("document-store"), &env).is_some());
        }
        assert!(
            live_root_of(
                &temp.join("evb-viewer-u501-abc").join("document-store"),
                &env
            )
            .is_some()
        );
        assert!(live_root_of(&temp.join("evb-store-copy"), &env).is_none());
        assert!(live_root_of(&home.join("Documents").join("copy"), &env).is_none());
        let user_data_parent = live[0].parent().unwrap();
        assert!(live_root_of(&user_data_parent.join("EVB Viewer Next"), &env).is_none());
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
