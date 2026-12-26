//! The external server's persistent bearer token, `agent-mcp/bearer-token` in
//! the profile, as `localMcpTokenStore.ts` keeps it: 64 lowercase hex digits
//! in a private regular file owned by the user, never through a link. A
//! token in a file with loose permissions, an oversized file or bad content
//! is rotated. A copied client configuration keeps working while the file
//! keeps its token.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
    sync::{Mutex, PoisonError},
};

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
    Token(String),
    Rotate,
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(
            "the local MCP token directory must be a regular directory",
        ));
    }
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "the local MCP token directory is not owned by the current user",
        ));
    }
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other(
            "the local MCP token directory must be a regular directory",
        ));
    }
    Ok(())
}

fn check_file(meta: &fs::Metadata) -> io::Result<()> {
    if !meta.file_type().is_file() {
        return Err(io::Error::other(
            "the local MCP token must be a regular file, not a link or special file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other(
                "the local MCP token file is not owned by the current user",
            ));
        }
    }
    Ok(())
}

fn private_mode(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o777 == 0o600
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

fn open_read(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        a.len() == b.len() && a.modified().ok() == b.modified().ok()
    }
}

fn read(path: &Path) -> io::Result<Found> {
    for _ in 0..RETRIES {
        let before = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
            Err(error) => return Err(error),
        };
        check_file(&before)?;
        if !private_mode(&before) {
            return Ok(Found::Rotate);
        }
        let file = match open_read(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let opened = file.metadata()?;
        check_file(&opened)?;
        let after = fs::symlink_metadata(path)?;
        if !same(&before, &opened) || !same(&opened, &after) {
            continue;
        }
        if opened.len() > MAX_BYTES {
            return Ok(Found::Rotate);
        }
        let mut text = String::new();
        if file.take(MAX_BYTES).read_to_string(&mut text).is_err() {
            return Ok(Found::Rotate);
        }
        let token = text.trim();
        return Ok(if is_token(token) {
            Found::Token(token.to_owned())
        } else {
            Found::Rotate
        });
    }
    Err(io::Error::other(
        "the local MCP token changed repeatedly while it was being read",
    ))
}

fn write_new(path: &Path, token: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(format!("{token}\n").as_bytes())?;
    crate::store::fsio::sync_file(&file)
}

/// The external server's token: `configured` (`EVB_MCP_TOKEN`) when set, else the persistent one.
pub fn external(profile: &Path, configured: Option<String>) -> io::Result<String> {
    match configured.filter(|token| !token.trim().is_empty()) {
        Some(token) => Ok(token.trim().to_owned()),
        None => ensure(profile),
    }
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
        let token = match read(&file)? {
            Found::Token(token) => return Ok(token),
            Found::Missing => {
                let token = generate()?;
                match write_new(&file, &token) {
                    Ok(()) => token,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Found::Rotate => {
                let token = generate()?;
                let temp = dir.join(format!(
                    ".bearer-token.{}.{}.tmp",
                    std::process::id(),
                    &generate()?[..24]
                ));
                let result = write_new(&temp, &token)
                    .and_then(|()| crate::store::gate::write())
                    .and_then(|_write| {
                        crate::store::fsio::retry_windows(|| fs::rename(&temp, &file))
                    });
                let _ = fs::remove_file(&temp);
                result?;
                token
            }
        };
        if let Found::Token(found) = read(&file)?
            && found == token
        {
            return Ok(token);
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
