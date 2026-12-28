//! The external server's persistent bearer token, `agent-mcp/bearer-token` in
//! the profile, as `localMcpTokenStore.ts` keeps it: 64 lowercase hex digits
//! in a private regular file. Rotate an unverified token before serving.
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    sync::{Mutex, PoisonError},
};

#[cfg(windows)]
pub(super) mod windows;
#[cfg(all(test, windows))]
mod windows_tests;

const DIRECTORY: &str = "agent-mcp";
const FILE: &str = "bearer-token";
const MAX_BYTES: u64 = 128;
const RETRIES: usize = 3;

#[cfg(test)]
pub fn path(profile: &Path) -> std::path::PathBuf {
    profile.join(DIRECTORY).join(FILE)
}

pub fn is_token(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 32 random bytes as hex, the form every EVB token takes.
pub fn generate() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

enum Found {
    Missing,
    Token(String, bool), // Value and whether parent permissions can no longer propagate.
    Rotate,
}

fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(
            "the local MCP token directory must be a regular directory",
        ));
    }
    #[cfg(unix)]
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "the local MCP token directory is not owned by the current user",
        ));
    }
    #[cfg(unix)]
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
fn open_private(path: &Path) -> io::Result<Option<(File, bool)>> {
    let check = |meta: &fs::Metadata| {
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other(
                "expected a regular MCP token file owned by this user",
            ));
        }
        Ok(())
    };
    for _ in 0..RETRIES {
        let before = fs::symlink_metadata(path)?;
        check(&before)?;
        if before.mode() & 0o777 != 0o600 {
            return Ok(None);
        }
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            opened => opened?,
        };
        let opened = file.metadata()?;
        check(&opened)?;
        let same = |m: fs::Metadata| m.dev() == opened.dev() && m.ino() == opened.ino();
        if same(before) && same(fs::symlink_metadata(path)?) {
            return Ok(Some((file, true)));
        }
    }
    Err(io::Error::other(
        "the local MCP token changed repeatedly while it was being read",
    ))
}

#[cfg(windows)]
fn open_private(path: &Path) -> io::Result<Option<(File, bool)>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    // A directory writer can swap the entry, so verify the handle we actually read.
    let mut opts = File::options();
    opts.read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = match crate::store::fsio::retry_windows(|| opts.open(path)) {
        Err(e) if e.raw_os_error() == Some(5) => return Ok(None), // ERROR_ACCESS_DENIED
        opened => opened?,
    };
    windows::private(file)
}

fn read(path: &Path) -> io::Result<Found> {
    let (file, protected) = match open_private(path) {
        Ok(Some(file)) => file,
        Err(e) if cfg!(windows) && e.raw_os_error() != Some(2) => return Err(e),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
        Err(e) => return Err(e),
        Ok(None) => return Ok(Found::Rotate),
    };
    let mut text = String::new();
    match file.take(MAX_BYTES + 1).read_to_string(&mut text) {
        Ok(n) if n as u64 <= MAX_BYTES && is_token(text.trim()) => {
            Ok(Found::Token(text.trim().to_owned(), protected))
        }
        Err(e) if cfg!(windows) && e.kind() != io::ErrorKind::InvalidData => Err(e),
        _ => Ok(Found::Rotate),
    }
}

fn write_new(path: &Path, token: &str) -> io::Result<()> {
    #[cfg(windows)]
    let mut file = windows::create(path, windows::volume_flags)?;
    #[cfg(unix)]
    let mut file = {
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file
    };
    file.write_all(format!("{token}\n").as_bytes())?;
    crate::store::fsio::sync_file(&file)
}

fn configured(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Cleanup may only prove ownership with an existing key. Never repair storage here.
pub fn existing(profile: &Path, value: Option<String>) -> Option<String> {
    configured(value).or_else(|| {
        let dir = profile.join(DIRECTORY);
        if !fs::symlink_metadata(&dir).ok()?.is_dir() {
            return None;
        }
        match read(&dir.join(FILE)).ok()? {
            Found::Token(token, true) => Some(token),
            _ => None,
        }
    })
}

/// Only server startup may create or replace the persistent key.
pub fn external(profile: &Path, value: Option<String>) -> io::Result<String> {
    configured(value).map_or_else(|| ensure(profile), Ok)
}

/// The persistent token, created or rotated as needed. Several workers can ask at once, so one of
/// them must not read what another has half written.
pub fn ensure(profile: &Path) -> io::Result<String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = profile.join(DIRECTORY);
    let file = dir.join(FILE);
    private_dir(&dir)?;
    for _ in 0..RETRIES {
        let found = read(&file)?;
        let missing = matches!(found, Found::Missing);
        let token = match found {
            Found::Token(token, true) => return Ok(token),
            Found::Token(token, false) => token,
            _ => generate()?,
        };
        if !cfg!(windows) && missing {
            match write_new(&file, &token) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
        } else {
            let temp = dir.join(format!(
                ".bearer-token.{}.{}.tmp",
                std::process::id(),
                &generate()?[..24]
            ));
            let result = write_new(&temp, &token)
                .and_then(|()| crate::store::gate::write())
                .and_then(|_write| crate::store::fsio::retry_windows(|| fs::rename(&temp, &file)));
            let _ = fs::remove_file(&temp);
            result?;
        }
        #[cfg(all(test, windows))]
        crate::store::drill::point("mcp-token-published")?;
        if matches!(read(&file)?, Found::Token(value, true) if value == token) {
            return Ok(token);
        }
        if cfg!(windows) {
            break;
        }
    }
    Err(io::Error::other(
        "unable to create a stable local MCP token file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_created_private_reused_and_rotated_when_unsafe() {
        let dir = tempfile::tempdir().unwrap();
        let first = ensure(dir.path()).unwrap();
        assert!(is_token(&first));
        assert_eq!(ensure(dir.path()).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let meta = fs::metadata(path(dir.path())).unwrap();
            assert_eq!(meta.mode() & 0o777, 0o600);
            assert_eq!(
                fs::metadata(dir.path().join(DIRECTORY)).unwrap().mode() & 0o777,
                0o700
            );
            fs::set_permissions(path(dir.path()), fs::Permissions::from_mode(0o644)).unwrap();
            let rotated = ensure(dir.path()).unwrap();
            assert_ne!(rotated, first);
            assert_eq!(
                fs::metadata(path(dir.path())).unwrap().mode() & 0o777,
                0o600
            );
        }
        fs::write(path(dir.path()), "not a token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path(dir.path()), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let replaced = ensure(dir.path()).unwrap();
        assert!(is_token(&replaced));
        let leftovers: Vec<_> = fs::read_dir(dir.path().join(DIRECTORY))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from(FILE)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_token_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, format!("{}\n", "a".repeat(64))).unwrap();
        fs::create_dir(dir.path().join(DIRECTORY)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, path(dir.path())).unwrap();
        assert!(ensure(dir.path()).is_err());
        assert_eq!(
            fs::read_to_string(&elsewhere).unwrap().trim(),
            "a".repeat(64)
        );
    }
}
