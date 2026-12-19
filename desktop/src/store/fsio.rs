//! File-system steps of `nodeStorePort.ts` and `atomicReplace.ts`: durable writes, exclusive copies,
//! moves into absent paths, and the bounded retry Windows needs while another reader holds a file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `WINDOWS_TRANSIENT_LOCK_RETRY_DELAYS_MS`.
const WINDOWS_RETRY_DELAYS_MS: [u64; 5] = [10, 25, 50, 100, 200];

pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the system random source is available");
    super::witness::hex(&buffer)
}

/// `crypto.randomUUID()`.
pub fn random_uuid() -> String {
    let hex = random_hex(16);
    format!(
        "{}-{}-4{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// A sharing violation, lock violation or access denial: what Windows reports while another program has a
/// file open without delete sharing (`EBUSY`, `EPERM`, `EACCES` to Node).
fn is_windows_transient(error: &io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(5 | 32 | 33)))
}

/// `retryOnWindowsTransientLock`: once elsewhere; on Windows a few times on a bounded schedule.
pub fn retry_windows<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut delays = WINDOWS_RETRY_DELAYS_MS.iter();
    loop {
        match operation() {
            Err(error) if is_windows_transient(&error) => match delays.next() {
                Some(delay) => std::thread::sleep(Duration::from_millis(*delay)),
                None => return Err(error),
            },
            result => return result,
        }
    }
}

/// Makes `dir`'s entries durable. Windows cannot open a directory for flushing; NTFS journals entries.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    File::open(dir)?.sync_all()
}

pub fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = sync_dir(parent);
    }
}

/// Creates `dir` and its missing parents, each durably entered in its own parent.
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) if is_missing(&error) => {
            let parent = dir.parent().ok_or(error)?;
            ensure_dir(parent)?;
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    sync_parent(dir);
    Ok(())
}

/// `writeAtomic`: replaces `target` with `bytes` all-or-nothing, durable when it returns.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| invalid("no parent"))?;
    ensure_dir(parent)?;
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", random_uuid()));
    let temp = parent.join(name);
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        super::drill::point("manifest-temp-written")?;
        retry_windows(|| fs::rename(&temp, target))
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    sync_dir(parent)
}

/// Copies `source` to the absent `target`, cloning where the platform can (APFS, Btrfs, XFS).
pub fn copy_new(source: &Path, target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("file exists: {}", target.display()),
            ));
        }
        Err(error) if is_missing(&error) => {}
        Err(error) => return Err(error),
    }
    if let Err(error) = fs::copy(source, target) {
        let _ = fs::remove_file(target);
        return Err(error);
    }
    Ok(())
}

/// `copyNewWorkingFile`: a private copy its owner can read and write, whatever the source's permissions.
pub fn copy_new_working(source: &Path, target: &Path) -> io::Result<()> {
    copy_new(source, target)?;
    let owned = (|| {
        let mut permissions = fs::metadata(target)?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if permissions.mode() & 0o600 != 0o600 {
                permissions.set_mode(0o600);
                fs::set_permissions(target, permissions)?;
            }
        }
        #[cfg(not(unix))]
        if permissions.readonly() {
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "on Windows this clears the read-only attribute of a private copy only"
            )]
            permissions.set_readonly(false);
            fs::set_permissions(target, permissions)?;
        }
        Ok(())
    })();
    if owned.is_err() {
        let _ = fs::remove_file(target);
    }
    owned
}

/// Whether two paths name one file (`isSameFile`), as a hard link or a move a crash cut short leaves them.
pub fn same_file(left: &Path, right: &Path) -> bool {
    match (
        super::witness::path_stat(left),
        super::witness::path_stat(right),
    ) {
        (Ok(Some(left)), Ok(Some(right))) => left.dev == right.dev && left.ino == right.ino,
        _ => false,
    }
}

/// `isNoHardLinkError`: what `link` reports on a volume without hard links (FAT32, exFAT, some shares) or
/// across volumes: EXDEV, ENOTSUP, EOPNOTSUPP, EPERM, EMLINK, EISDIR, and the Windows errors Node maps to them.
fn is_no_hard_link(error: &io::Error) -> bool {
    let codes: &[i32] = if cfg!(windows) {
        &[1, 5, 17, 50, 1142]
    } else if cfg!(target_vendor = "apple") {
        &[1, 18, 21, 31, 45, 102]
    } else {
        &[1, 18, 21, 31, 95]
    };
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&code))
}

/// `moveFileToMissingPath`: a hard link that refuses an existing entry, then the source's unlink, whose
/// failure `keep_source_on_error` tolerates. On a volume without hard links, a check and a rename.
pub fn move_to_missing(source: &Path, target: &Path, keep_source_on_error: bool) -> io::Result<()> {
    match retry_windows(|| fs::hard_link(source, target)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
        Err(error) if is_no_hard_link(&error) => {
            return retry_windows(|| {
                if fs::symlink_metadata(target).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("file exists: {}", target.display()),
                    ));
                }
                fs::rename(source, target)
            });
        }
        Err(error) => return Err(error),
    }
    super::drill::point("move-linked")?;
    match retry_windows(|| fs::remove_file(source)) {
        Err(error) if !is_missing(&error) && !keep_source_on_error => Err(error),
        _ => Ok(()),
    }
}

/// Removes a file or a directory tree; a missing path is not an error.
pub fn remove(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => retry_windows(|| fs::remove_file(path)),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if !is_missing(&error) => Err(error),
        _ => Ok(()),
    }
}

pub fn list(dir: &Path) -> io::Result<Vec<String>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect(),
        Err(error) if is_missing(&error) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// `assertNoSymlinkPathSegments`: refuses a path any of whose existing components is a symbolic link.
pub fn assert_no_symlink(path: &Path) -> io::Result<()> {
    let mut walked = PathBuf::new();
    for component in path.components() {
        walked.push(component);
        if matches!(
            component,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        match fs::symlink_metadata(&walked) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(invalid(format!(
                    "refusing a path through a symbolic link: {}",
                    walked.display()
                )));
            }
            Ok(_) => {}
            Err(error) if is_missing(&error) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
