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

/// Nothing is there, or nothing can be: the volume takes no name that long.
pub fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || is_name_refused(error)
}

/// What stands at `path` itself, a link not followed.
pub fn entry(path: &Path) -> io::Result<fs::Metadata> {
    #[cfg(test)]
    super::drill::testing::takes_name(path)?;
    fs::symlink_metadata(path)
}

/// The volume takes no such name (`ENAMETOOLONG`, or `ERROR_INVALID_NAME` for a long one on Windows).
pub fn is_name_refused(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidFilename
        || (cfg!(windows) && error.raw_os_error() == Some(123))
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

/// Brings the bytes of an open file or folder to the disk. Use it for every such write: `File::sync_all` alone
/// fails on some network shares under macOS.
pub fn sync_file(file: &File) -> io::Result<()> {
    evb_updater::sync_file_with(file, |file| {
        super::drill::point("full-sync")?;
        file.sync_all()
    })
}

/// Makes `dir`'s entries durable. Windows cannot open a directory for flushing; NTFS journals entries.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    sync_file(&File::open(dir)?)
}

/// What is known after the flush of a folder that did not fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flushed {
    /// The change is on the disk, or the file system offers no flush of a folder and this is all there is.
    Done,
    /// Nobody could tell. The change stands, and what would be needed after a power loss must stay until later.
    Unknown,
}

/// Makes the name of `path` durable after a rename, or its absence after a removal. Fails only where the disk
/// or the share says that it may lose the change: until a later flush succeeds, a power loss can bring back
/// what was there before. Whoever ignores that says why.
pub fn sync_parent(path: &Path) -> io::Result<()> {
    flush_parent(path).map(drop)
}

/// As `sync_parent`, for whoever holds something that a power loss would make necessary again.
pub fn flush_parent(path: &Path) -> io::Result<Flushed> {
    let Some(parent) = path.parent() else {
        return Ok(Flushed::Done);
    };
    // Windows cannot open a folder for flushing; NTFS journals entries.
    if cfg!(windows) {
        return super::drill::point("folder-flush").map(|()| Flushed::Done);
    }
    let flushed = match super::drill::point("folder-open").and_then(|()| File::open(parent)) {
        Ok(folder) => match super::drill::point("folder-flush").and_then(|()| sync_file(&folder)) {
            // Many network shares cannot flush a folder at all.
            Err(error) if is_not_offered(&error) => Ok(()),
            flushed => flushed,
        },
        Err(error) if is_lost_write(&error) => return Err(error),
        // A drop box takes files and lets nobody read its names.
        Err(_) => {
            super::drill::point("unreadable-flush").and_then(|()| flush_unreadable(parent, path))
        }
    };
    match flushed {
        Ok(()) => Ok(Flushed::Done),
        Err(error) if is_lost_write(&error) => Err(error),
        Err(error) => {
            log::warn!("Cannot tell whether a folder reached the disk: {error}");
            Ok(Flushed::Unknown)
        }
    }
}

/// Flushes a folder that its reader may not open, through the whole file system of `inside`, a file in it.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn flush_unreadable(folder: &Path, inside: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let file = File::open(inside)?;
    if file.metadata()?.dev() != fs::metadata(folder)?.dev() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    loop {
        // SAFETY: the descriptor stays open for the call.
        if unsafe { libc::syncfs(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Flushes a folder that its reader may not open. A handle that only searches is enough for that.
#[cfg(target_vendor = "apple")]
fn flush_unreadable(folder: &Path, _inside: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let folder = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_SEARCH)
        .open(folder)?;
    sync_file(&folder)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn flush_unreadable(_folder: &Path, _inside: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// What a file system answers that knows no flush of a folder.
#[cfg(unix)]
fn is_not_offered(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [
            libc::EINVAL,
            libc::ENOTTY,
            libc::ENOSYS,
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
        ]
        .contains(&code)
    })
}

#[cfg(not(unix))]
fn is_not_offered(_error: &io::Error) -> bool {
    false
}

/// A real failure of the disk, the volume or the connection, as opposed to a flush it does not offer.
fn is_lost_write(error: &io::Error) -> bool {
    #[cfg(unix)]
    let is_lost = matches!(
        error.raw_os_error(),
        Some(
            libc::EIO
                | libc::ENOSPC
                | libc::EDQUOT
                | libc::ENXIO
                | libc::ENODEV
                | libc::EROFS
                | libc::ESTALE
                | libc::ETIMEDOUT
                | libc::ENOTCONN
                | libc::ECONNRESET
                | libc::ECONNABORTED
                | libc::ENETDOWN
                | libc::ENETUNREACH
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
        )
    );
    // Windows flushes no folder, so nothing fails there.
    #[cfg(not(unix))]
    let is_lost = false;
    is_lost || super::drill::is_forced(error)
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
    // Nothing is in the folder yet, so the caller can still stop, and any other answer costs nothing.
    match dir.parent().map_or(Ok(()), sync_dir) {
        Err(error) if is_lost_write(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Creates `dir` for this user alone, or takes the rights of others from the one there. Windows
/// needs nothing: the folders we use this for are in the user's own profile.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    keep_private(dir);
    Ok(())
}

/// Takes the rights of other users from our own file or folder at `path`. A link or something of
/// another user stays as it is, and so does all on a disk without rights.
pub fn keep_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return;
        };
        // SAFETY: geteuid takes no arguments.
        let ours = metadata.uid() == unsafe { libc::geteuid() };
        if ours && !metadata.is_symlink() && metadata.mode() & 0o077 != 0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(metadata.mode() & 0o700));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// New files opened with `options` are for this user alone.
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// `writeAtomic`: replaces `target` with `bytes` all-or-nothing, durable when it returns.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(target, bytes, &mut OpenOptions::new())
}

/// `write_atomic` of a file for this user alone.
pub fn write_private(target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(target, bytes, private_file(&mut OpenOptions::new()))
}

fn replace_with(target: &Path, bytes: &[u8], options: &mut OpenOptions) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| invalid("no parent"))?;
    ensure_dir(parent)?;
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", random_uuid()));
    let temp = parent.join(name);
    let written = (|| {
        let mut file = options.write(true).create_new(true).open(&temp)?;
        file.write_all(bytes)?;
        sync_file(&file)?;
        drop(file);
        super::drill::point("manifest-temp-written")?;
        retry_windows(|| fs::rename(&temp, target))
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    #[cfg(test)]
    super::drill::point("atomic-directory-sync")?;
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
    own(target)
}

/// As `copy_new_working`, only where the disk shares the bytes instead of copying them.
pub fn clone_new_working(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(test)]
    if NO_CLONE.get() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    reflink_copy::reflink(source, target)?;
    own(target)
}

#[cfg(test)]
thread_local! {
    /// Makes this thread's disks ones that cannot clone.
    pub static NO_CLONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Lets the owner of a new copy read, write and remove it.
fn own(target: &Path) -> io::Result<()> {
    let owned = (|| {
        // A copy of a file locked in Finder is locked too: nothing could change or remove it. The other
        // flags stay: clearing the compressed one would unpack the file.
        #[cfg(target_os = "macos")]
        {
            use std::os::{macos::fs::MetadataExt, unix::ffi::OsStrExt};
            let flags = fs::metadata(target)?.st_flags();
            let unlocked = flags & !(libc::UF_IMMUTABLE | libc::UF_APPEND);
            if unlocked != flags {
                let name = std::ffi::CString::new(target.as_os_str().as_bytes())?;
                // SAFETY: the name is NUL-terminated.
                if unsafe { libc::chflags(name.as_ptr(), unlocked) } != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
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

/// `path` for a Windows call, NUL-terminated and free of the old length limit.
#[cfg(windows)]
pub fn wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    let path = std::path::absolute(path)?;
    let (prefix, skip) = match path.components().next() {
        Some(Component::Prefix(part)) => match part.kind() {
            Prefix::Disk(_) => (r"\\?\", 0),
            Prefix::UNC(_, _) => (r"\\?\UNC\", 2),
            _ => ("", 0),
        },
        _ => ("", 0),
    };
    Ok(prefix
        .encode_utf16()
        .chain(path.as_os_str().encode_wide().skip(skip))
        .chain([0])
        .collect())
}

/// Renames `source` in one step, unless something is at `target`. A volume may have no such call.
pub fn rename_to_missing(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let moved = {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let from = CString::new(source.as_os_str().as_bytes())?;
        let to = CString::new(target.as_os_str().as_bytes())?;
        // SAFETY: both paths are NUL-terminated and outlive the call.
        unsafe {
            #[cfg(target_os = "linux")]
            {
                let cwd = libc::AT_FDCWD;
                libc::renameat2(cwd, from.as_ptr(), cwd, to.as_ptr(), libc::RENAME_NOREPLACE) == 0
            }
            #[cfg(target_vendor = "apple")]
            {
                libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) == 0
            }
        }
    };
    #[cfg(windows)]
    let moved = {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let from = wide(source)?;
        let to = wide(target)?;
        // SAFETY: both paths are NUL-terminated and outlive the call.
        unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) != 0 }
    };
    if moved {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `moveFileToMissingPath`: a hard link that refuses an existing entry, then the source's unlink, whose
/// failure `keep_source_on_error` tolerates. Volumes refuse a hard link or an exclusive rename with many
/// different errors, so any failure but an existing entry goes on to the next way. The last one, a plain
/// rename, checks the target immediately before: it is what moved a replaced file aside, so a Save that got
/// that far can finish or be undone.
pub fn move_to_missing(source: &Path, target: &Path, keep_source_on_error: bool) -> io::Result<()> {
    #[cfg(test)]
    super::drill::testing::takes_name(target)?;
    let linked = super::drill::point("move-hard-link")
        .and_then(|()| retry_windows(|| fs::hard_link(source, target)));
    match linked {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {
            return retry_windows(|| {
                let exclusive = super::drill::point("move-exclusive-rename")
                    .and_then(|()| rename_to_missing(source, target));
                match exclusive {
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {}
                    result => return result,
                }
                match fs::symlink_metadata(target) {
                    Ok(_) => Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("file exists: {}", target.display()),
                    )),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        super::drill::point("move-plain-rename")?;
                        fs::rename(source, target)
                    }
                    Err(error) => Err(error),
                }
            });
        }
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

/// An error together with the folder the user has to look at.
#[derive(Debug)]
struct Located {
    folder: PathBuf,
    error: io::Error,
}

impl std::fmt::Display for Located {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for Located {}

/// Keeps the first folder: the place closest to the failure knows best.
pub(crate) fn at(folder: &Path, error: io::Error) -> io::Error {
    if folder_of(&error).is_some() {
        return error;
    }
    let folder = folder.to_owned();
    io::Error::new(error.kind(), Located { folder, error })
}

pub(crate) fn folder_of(error: &io::Error) -> Option<&Path> {
    let located = error.get_ref()?.downcast_ref::<Located>()?;
    Some(&located.folder)
}

pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// macOS keeps `/tmp` and `/var` as links into `/private`. `assertNoSymlinkPathSegments` admits exactly
/// these two, and only while they resolve there.
const SYSTEM_LINKS: &[(&str, &str)] = &[("/tmp", "/private/tmp"), ("/var", "/private/var")];

fn is_allowed_system_link(segment: &Path) -> bool {
    SYSTEM_LINKS.iter().any(|(link, target)| {
        segment == Path::new(link)
            && fs::canonicalize(segment).is_ok_and(|real| real == Path::new(target))
    })
}

/// `assertNoSymlinkPathSegments`: refuses a path any existing segment of which, the file itself included,
/// is a symbolic link (on Windows also a junction, but not the other reparse points, such as a OneDrive
/// folder), apart from the two macOS system links. Missing segments are skipped. A destination enters the
/// store resolved (`resolve_destination`), so this refuses only a link swapped in after that.
pub fn assert_no_symlink(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    if let Some(segment) = link_segment(&path)? {
        return Err(invalid(format!(
            "Invalid file path: symlink path segment is not allowed ({})",
            segment.display()
        )));
    }
    Ok(())
}

fn link_segment(path: &Path) -> io::Result<Option<&Path>> {
    for segment in path
        .ancestors()
        .filter(|segment| segment.parent().is_some())
    {
        match fs::symlink_metadata(segment) {
            Ok(meta) if meta.file_type().is_symlink() && !is_allowed_system_link(segment) => {
                return Ok(Some(segment));
            }
            Ok(_) => {}
            Err(error) if is_missing(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

pub(crate) fn resolve_linked_directory(path: PathBuf) -> io::Result<PathBuf> {
    let Some(link) = link_segment(&path)? else {
        return Ok(path);
    };
    let resolved = plain(fs::canonicalize(link)?);
    if path == link {
        return Ok(resolved);
    }
    Ok(resolved.join(path.strip_prefix(link).expect("ancestor")))
}

/// The spelling a destination is kept under: absolute, with its folder resolved once, so a folder reached
/// through a symbolic link saves where the link pointed when the document was opened or saved as. The file
/// name stays as given: a destination that is itself a link is refused at publication, as the old app does.
pub fn resolve_destination(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
        return Ok(absolute);
    };
    Ok(match fs::canonicalize(parent) {
        Ok(parent) => plain(parent).join(name),
        Err(_) => absolute,
    })
}

/// Drops the `\\?\` prefix Windows `canonicalize` adds, keeping the spelling the old app records.
fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let Some(text) = path.to_str() else {
            return path;
        };
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(rest);
        }
    }
    path
}
