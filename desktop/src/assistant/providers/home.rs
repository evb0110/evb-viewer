//! Account directories for probes and chats, as in assistantInstances.ts.
use super::{Blocked, Driver, Instance, ShellEnvironment, Vars, set_env, value};
use std::{
    fs,
    path::{Path, PathBuf, absolute},
};

const UNAVAILABLE: Blocked = Blocked::Refused("dialogs.agentAssistant.providerFailureFallback");

fn user_home(shell: &ShellEnvironment) -> Result<PathBuf, Blocked> {
    value(shell.get(), "HOME")
        .or_else(|| value(shell.get(), "USERPROFILE"))
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or(UNAVAILABLE)
}

pub(super) fn expand(path: &Path, shell: &ShellEnvironment) -> Result<PathBuf, Blocked> {
    let Some(text) = path.to_str().map(str::trim) else {
        return Ok(path.to_owned());
    };
    if text == "~" {
        return user_home(shell);
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return Ok(user_home(shell)?.join(rest));
    }
    Ok(text.into())
}

fn resolve_dir(path: PathBuf, cwd: &Path) -> Result<PathBuf, Blocked> {
    let joined = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    absolute(joined).map_err(|_| UNAVAILABLE)
}

pub(super) fn apply(
    instance: &Instance,
    shell: &ShellEnvironment,
    cwd: &Path,
    env: &mut Vars,
) -> Result<(), Blocked> {
    let key = super::account::home_var(instance.driver);
    let configured = instance.home_path.as_deref();
    let home = if instance.driver == Driver::Codex
        && let Some(shadow) = &instance.shadow_home_path
    {
        let base = match configured {
            Some(path) => resolve_dir(expand(path, shell)?, cwd)?,
            None => resolve_dir(user_home(shell)?.join(".codex"), cwd)?,
        };
        let shadow = resolve_dir(expand(shadow, shell)?, cwd)?;
        ensure_shadow(&base, &shadow)?;
        shadow
    } else {
        let variable = value(env, key).map(Path::new);
        let Some(path) = configured.or(variable) else {
            return Ok(());
        };
        let path = expand(path, shell)?;
        if path.as_os_str().is_empty() {
            return Ok(());
        }
        // Setting even the default directory changes Claude's macOS Keychain
        // identity. Only pass it explicitly if the variable was already set.
        let path = resolve_dir(path, cwd)?;
        if instance.driver == Driver::Claude
            && variable.is_none()
            && path == resolve_dir(user_home(shell)?.join(".claude"), cwd)?
        {
            return Ok(());
        }
        path
    };
    set_env(env, key, home.into());
    Ok(())
}

/// Never rearrange an existing home. For a new one, configuration and
/// sessions are shared where links are supported, but sign-in stays private.
fn ensure_shadow(base: &Path, shadow: &Path) -> Result<(), Blocked> {
    if base == shadow || crate::store::fsio::leads_to_one_file(base, shadow) {
        return Err(Blocked::Refused("dialogs.agentAssistant.shadowSameAsBase"));
    }
    match fs::symlink_metadata(shadow) {
        Ok(_) if shadow.is_dir() => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(UNAVAILABLE),
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(true)
        .create(shadow)
        .map_err(|_| UNAVAILABLE)?;
    let Ok(entries) = fs::read_dir(base) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(
                "auth.json"
                    | "auth.lock"
                    | "models_cache.json"
                    | "log"
                    | "memories"
                    | "tmp"
                    | ".DS_Store"
            )
        ) || entry.path() == shadow
        {
            continue;
        }
        let target = shadow.join(name);
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(entry.path(), target);
        #[cfg(windows)]
        if entry.path().is_dir() {
            let _ = std::os::windows::fs::symlink_dir(entry.path(), target);
        } else {
            let _ = std::os::windows::fs::symlink_file(entry.path(), target);
        }
    }
    Ok(())
}
