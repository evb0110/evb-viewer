//! File-system steps of `nodeStorePort.ts` and `atomicReplace.ts`: durable writes, exclusive copies,
//! moves into absent paths, and the bounded retry Windows needs while another reader holds a file.

use super::witness;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
        super::reach::still_wanted()?;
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
    sync_dir_for(dir, dir)
}

fn sync_dir_for(dir: &Path, owner: &Path) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    let _step = super::reach::step(owner);
    sync_file(&File::open(dir)?)
}

pub fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = sync_dir_for(parent, path);
    }
}

/// Creates `dir` and its missing parents, each durably entered in its own parent.
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    super::reach::still_wanted()?;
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

/// Failure of an atomic replacement, telling a failure before `target` was replaced from a
/// directory-flush failure after the new bytes already took `target`'s name.
#[derive(Debug)]
pub enum AtomicWriteError {
    BeforeReplace(io::Error),
    AfterReplace(io::Error),
}

impl AtomicWriteError {
    pub fn into_io(self) -> io::Error {
        match self {
            Self::BeforeReplace(error) | Self::AfterReplace(error) => error,
        }
    }
}

/// `writeAtomic`: replaces `target`, one of our own files, with `bytes` all-or-nothing, durable when it returns.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(target, bytes, &mut OpenOptions::new()).map_err(AtomicWriteError::into_io)
}

/// As `write_atomic`, distinguishing a failure before replacing `target` from a directory-flush
/// failure after replacement.
pub fn write_atomic_checked(target: &Path, bytes: &[u8]) -> Result<(), AtomicWriteError> {
    replace_with(target, bytes, &mut OpenOptions::new())
}

/// `write_atomic` of a file for this user alone.
pub fn write_private(target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(target, bytes, private_file(&mut OpenOptions::new()))
        .map_err(AtomicWriteError::into_io)
}

/// As `write_atomic`, in a folder of the user, which can be on a drive that never answers.
pub fn write_atomic_on_drive(target: &Path, bytes: &[u8]) -> io::Result<()> {
    super::reach::still_wanted()?;
    replace_file(target, bytes, &mut OpenOptions::new()).map_err(AtomicWriteError::into_io)
}

fn replace_with(
    target: &Path,
    bytes: &[u8],
    options: &mut OpenOptions,
) -> Result<(), AtomicWriteError> {
    let _write = super::gate::write().map_err(AtomicWriteError::BeforeReplace)?;
    replace_file(target, bytes, options)
}

fn replace_file(
    target: &Path,
    bytes: &[u8],
    options: &mut OpenOptions,
) -> Result<(), AtomicWriteError> {
    let parent = target
        .parent()
        .ok_or_else(|| AtomicWriteError::BeforeReplace(invalid("no parent")))?;
    ensure_dir(parent).map_err(AtomicWriteError::BeforeReplace)?;
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", random_uuid()));
    let temp = parent.join(name);
    let mut file = options
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(AtomicWriteError::BeforeReplace)?;
    let written = (|| {
        file.write_all(bytes)?;
        sync_file(&file)?;
        drop(file);
        super::drill::point("manifest-temp-written")?;
        retry_windows(|| fs::rename(&temp, target))
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(AtomicWriteError::BeforeReplace(error));
    }
    #[cfg(test)]
    super::drill::point("atomic-directory-sync").map_err(AtomicWriteError::AfterReplace)?;
    sync_dir_for(parent, target).map_err(AtomicWriteError::AfterReplace)
}

/// Lets `copy` make `target`, an absent file of our own. It can wait for a drive before it even creates its
/// file, and the app or the next start can have a file of that name by then. So it copies under a name of its
/// own, and the copy gets its place only while somebody waits for it and the store is still ours.
fn place_copy(target: &Path, copy: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    super::reach::still_wanted()?;
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", random_uuid()));
    let temp = target.with_file_name(name);
    copy(&temp)?;
    let placed = (|| {
        let _write = super::gate::write()?;
        rename_to_missing(&temp, target).or_else(|_| move_to_missing(&temp, target, false))
    })();
    if placed.is_err() {
        let _ = fs::remove_file(&temp);
    }
    placed
}

/// Copies `source` to the absent `target`, cloning where the platform can (APFS, Btrfs, XFS).
pub fn copy_new(source: &Path, target: &Path) -> io::Result<()> {
    super::reach::still_wanted()?;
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
    #[cfg(test)]
    super::reach::drills::copy(source);
    #[cfg(test)]
    super::drill::point("copy-new-checked")?;
    copy_bytes(source, target)
}

/// So little is copied at once that others see soon that the copy goes on (`lease::beat`), also on a slow drive.
const PIECE: usize = 64 << 10;
/// Bytes that wait for one flush. A flush shows no progress, so a slow drive gets fewer of them.
const FLUSHED: std::ops::RangeInclusive<usize> = PIECE..=32 << 20;

fn copy_bytes(source: &Path, target: &Path) -> io::Result<()> {
    let mut from = File::open(source)?;
    let permissions = from.metadata()?.permissions();
    if clone(source, target).is_ok() {
        // macOS has copied them, and a file locked in Finder takes none.
        let applied = fs::metadata(target).and_then(|meta| {
            if meta.permissions() == permissions {
                Ok(())
            } else {
                fs::set_permissions(target, permissions)
            }
        });
        if applied.is_err() {
            let _ = fs::remove_file(target);
        }
        return applied;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(permissions.mode());
    }
    let mut to = options.open(target)?;
    let copied = (|| {
        copy_pieces(&mut from, &mut to, |_| {})?;
        to.set_permissions(permissions)
    })();
    drop(to);
    if copied.is_err() {
        let _ = fs::remove_file(target);
    }
    copied
}

/// Both a new copy and a reserved Save need the same progress and flush checks.
/// The Save supplies a length-limited reader and hashes exactly the bytes written.
pub(super) fn copy_pieces(
    from: &mut impl Read,
    to: &mut File,
    mut written: impl FnMut(&[u8]),
) -> io::Result<()> {
    let mut piece = vec![0; PIECE];
    let (mut unflushed, mut at_once) = (0, *FLUSHED.start());
    loop {
        super::reach::still_wanted()?;
        let read = read_piece(from, &mut piece)?;
        if read == 0 {
            break;
        }
        super::reach::still_wanted()?;
        to.write_all(&piece[..read])?;
        written(&piece[..read]);
        super::drill::point("piece-copied")?;
        super::lease::beat();
        unflushed += read;
        if unflushed >= at_once {
            let since = Instant::now();
            // The system can tell of lost bytes only once: the last flush may succeed after it.
            sync_file(to)?;
            super::lease::beat();
            unflushed = 0;
            at_once = match since.elapsed().as_millis() {
                ..50 => (at_once * 2).min(*FLUSHED.end()),
                250.. => (at_once / 2).max(*FLUSHED.start()),
                _ => at_once,
            };
        }
    }
    Ok(())
}

/// Reads the next bytes, up to a piece, and shows others that this goes on. 0 at the end of the file.
pub(super) fn read_piece(file: &mut impl Read, into: &mut [u8]) -> io::Result<usize> {
    let most = into.len().min(PIECE);
    loop {
        match file.read(&mut into[..most]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            read => {
                super::lease::beat();
                return read;
            }
        }
    }
}

/// `copyNewWorkingFile`: a private copy its owner can read and write, whatever the source's permissions.
pub fn copy_new_working(source: &Path, target: &Path) -> io::Result<()> {
    place_copy(target, |target| {
        copy_new(source, target)?;
        own(target)
    })
}

/// As `copy_new_working`, only where the disk shares the bytes instead of copying them.
pub fn clone_new_working(source: &Path, target: &Path) -> io::Result<()> {
    place_copy(target, |target| {
        clone(source, target)?;
        own(target)
    })
}

fn clone(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(test)]
    if NO_CLONE.get() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    reflink_copy::reflink(source, target)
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

/// Whether both names hold one file, so that one of them can go. Some volumes give files no id, and some give one
/// id to several, so the same bytes are asked for too. A link is not the file it leads to. An error where nothing
/// tells: a file cannot be read or changes meanwhile, or (`Unsupported`) the volume does not show every change.
pub fn is_proved_same_file(left: &Path, right: &Path) -> io::Result<bool> {
    compare_names(left, right, false)
}

// Only an exclusive hard link we just created permits the full byte comparison
// to stand in for a change time. Pre-existing names still need both proofs.
fn compare_names(left: &Path, right: &Path, just_linked: bool) -> io::Result<bool> {
    use super::witness::{approval, path_stat, proves_unchanged, read_approved, same_as_file};
    if [left, right].into_iter().any(super::reach::is_known_silent) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let read = |path| -> io::Result<_> {
        match entry(path) {
            Ok(found) if found.is_file() => path_stat(path),
            Ok(_) => Ok(None),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    };
    let (Some(one), Some(two)) = (read(left)?, read(right)?) else {
        return Ok(false);
    };
    super::drill::point("one-file-found")?;
    let id = one.told_ino();
    if id != two.told_ino() || (id != 0 && one.dev != two.dev) {
        return Ok(false);
    }
    let changed = || io::Error::other("a file changed while it was compared");
    let seen = || io::Result::Ok((approval(left)?, approval(right)?));
    let before = seen()?;
    // Each file is once the one whose changes the reads would notice.
    let same_from = |path, other| {
        read_approved(path, |file, length| {
            Ok(path_stat(other)?.is_some_and(|other| other.size == length)
                && same_as_file(other, file, length)?)
        })
    };
    let mut same = same_from(left, right)?;
    if matches!(same, Some((true, _))) {
        same = same_from(right, left)?;
    }
    let (Some((same, _)), (Some(one), Some(two)), true) = (same, &before, seen()? == before) else {
        return Err(changed());
    };
    let reliable = proves_unchanged(one, one) && proves_unchanged(two, two);
    if same && !just_linked && !reliable {
        return Err(io::ErrorKind::Unsupported.into());
    }
    // The reads follow a link that took one of the names meanwhile.
    if same && !(entry(left)?.is_file() && entry(right)?.is_file()) {
        return Err(changed());
    }
    Ok(same)
}

/// Whether two paths lead to one file or folder (`isSameFile`), a link followed: by its id, or by the resolved
/// path where the volume gives no ids. A second hard link does not show there, so before a removal or an
/// overwrite `is_proved_same_file` is asked too.
pub fn leads_to_one_file(left: &Path, right: &Path) -> bool {
    if [left, right].into_iter().any(super::reach::is_known_silent) {
        return left == right;
    }
    let id = |path| {
        let stat = super::witness::path_stat(path).ok()??;
        Some((stat.dev, stat.told_ino()))
    };
    match (id(left), id(right)) {
        (Some((_, 0)), Some((_, 0))) => {
            let resolved = |path| fs::canonicalize(path).ok();
            resolved(left).is_some_and(|left| resolved(right) == Some(left))
        }
        (left, right) => left.is_some() && left == right,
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
///
/// Asks Windows to write the rename through to the disk (`MOVEFILE_WRITE_THROUGH`:
/// <https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw>). `FlushFileBuffers` speaks
/// only of the content. Without `MOVEFILE_REPLACE_EXISTING` it refuses a name that is taken, and without
/// `MOVEFILE_COPY_ALLOWED` it never copies.
pub fn rename_to_missing(source: &Path, target: &Path) -> io::Result<()> {
    super::reach::still_wanted()?;
    let _step = super::reach::step(source);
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
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

        let from = wide(source)?;
        let to = wide(target)?;
        // SAFETY: both paths are NUL-terminated and outlive the call.
        unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) != 0 }
    };
    if moved {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Try a hard link before falling back to rename. Once the link succeeds
/// an unlink failure must never start another move.
///
/// Calls with `keep_source_on_error` accept a link whose source remains.
///
/// Windows starts with a rename it is asked to write through: after a link or a plain rename, a loss of power
/// could take the new name back although the old version is already removed.
pub fn move_to_missing(source: &Path, target: &Path, keep_source_on_error: bool) -> io::Result<()> {
    match move_entry(source, target, rename_plain)? {
        Some(error) if !keep_source_on_error => Err(error),
        _ => Ok(()),
    }
}

/// Export requires both installation and removal. Save verifies the installed
/// bytes independently and records a staging name left after promotion.
pub fn move_to_new(source: &Path, target: &Path) -> io::Result<()> {
    match move_entry(source, target, reserve_new)? {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub(super) fn promote_to_new(source: &Path, target: &Path) -> io::Result<()> {
    move_entry(source, target, reserve_new).map(|_| ())
}

pub(super) enum Keep {
    New,
    Restore,
}

/// A kept version is in place even if its old name cannot be removed.
pub(super) fn move_for_keep(
    source: &Path,
    target: &Path,
    kind: Keep,
) -> io::Result<Option<PathBuf>> {
    let last = match kind {
        Keep::New => reserve_new,
        Keep::Restore => rename_plain,
    };
    Ok(move_entry(source, target, last)?.map(|_| source.to_owned()))
}

fn rename_plain(source: &Path, target: &Path) -> io::Result<()> {
    super::reach::still_wanted()?;
    fs::rename(source, target)
}

/// Only under the new name's lock. Never leave an empty placeholder at a
/// missing original during restoration. An outside write after the last
/// check and before rename remains possible on these volumes.
fn reserve_new(source: &Path, target: &Path) -> io::Result<()> {
    super::reach::still_wanted()?;
    let made = witness::stat(
        &OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?,
    )?;
    super::drill::point("move-reserved")?;
    let ours = || -> io::Result<bool> {
        Ok(regular_file(target)?
            && witness::path_stat(target)?.is_some_and(|now| {
                now.size == 0 && (now.dev, now.told_ino()) == (made.dev, made.told_ino())
            }))
    };
    if !ours()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    rename_plain(source, target).inspect_err(|_| {
        // A server may report a failure after it moved the file.
        if made.told_ino() != 0
            && super::reach::still_wanted().is_ok()
            && regular_file(source).unwrap_or(false)
        {
            let _ = unlink(
                target,
                || {
                    if ours()? {
                        Ok(())
                    } else {
                        Err(super::replace::changed())
                    }
                },
                "before-file-unlink",
            );
        }
    })
}

pub(super) fn lacks_identity(path: &Path) -> bool {
    matches!(super::witness::approval(path), Ok(Some(fact))
        if super::witness::file_id(&fact).is_none()
            && !super::witness::proves_unchanged(&fact, &fact))
}

// FAT and network filesystems can refuse links even within one folder.
// A transient I/O error is no reason to drop the no-replace guarantee.
fn links_unsupported(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::CrossesDevices
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::EPERM | libc::ENOSYS | libc::ENOTSUP)
        )
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(1 | 17 | 50 | 120))
    }
}

/// An unlink error after a successful link is separate from a failed installation.
fn move_entry(
    source: &Path,
    target: &Path,
    last_way: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Option<io::Error>> {
    #[cfg(test)]
    super::drill::testing::takes_name(target)?;
    let _step = super::reach::step(source);
    // The inner result is final: a share can answer with an error after it moved the file.
    #[cfg(windows)]
    if let Ok(settled) = retry_windows(|| {
        let renamed = super::drill::point("move-write-through")
            .and_then(|()| rename_to_missing(source, target));
        let Err(error) = renamed else {
            return Ok(Ok(()));
        };
        match (fs::symlink_metadata(source), fs::symlink_metadata(target)) {
            // Nothing was moved, so another way may be tried.
            (Ok(_), Err(missing)) if missing.kind() == io::ErrorKind::NotFound => Err(error),
            (Ok(_), Ok(_)) => Ok(Err(io::Error::new(io::ErrorKind::AlreadyExists, error))),
            _ => Ok(Err(error)),
        }
    }) {
        return settled.map(|()| None);
    }
    let linked = super::drill::point("move-hard-link")
        .and_then(|()| retry_windows(|| fs::hard_link(source, target)));
    match linked {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
        Err(link_error) => {
            return retry_windows(|| {
                let exclusive = super::drill::point("move-exclusive-rename")
                    .and_then(|()| rename_to_missing(source, target));
                match exclusive {
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {}
                    result => return result,
                }
                if !links_unsupported(&link_error) && lacks_identity(source) {
                    return Err(io::Error::new(link_error.kind(), link_error.to_string()));
                }
                match fs::symlink_metadata(target) {
                    Ok(_) => Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("file exists: {}", target.display()),
                    )),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        super::drill::point("move-plain-rename")?;
                        last_way(source, target)
                    }
                    Err(error) => Err(error),
                }
            })
            .map(|()| None);
        }
    }
    Ok(unlink_link_source(source, target, "move-linked")
        .err()
        .filter(|error| !is_missing(error)))
}

/// Moves `source` to `target` in one step of the volume that never replaces a file. Unlike
/// `move_to_missing` it fails on a volume without such a step. Once the target
/// exists, return the source name separately if its removal could not be proved.
pub fn create_from(source: &Path, target: &Path) -> io::Result<Option<PathBuf>> {
    let _step = super::reach::step(source);
    let linked = super::drill::point("move-hard-link")
        .and_then(|()| retry_windows(|| fs::hard_link(source, target)));
    match linked {
        Ok(()) => Ok(unlink_link_source(source, target, "create-linked")
            .err()
            .map(|_| source.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        Err(_) => super::drill::point("move-exclusive-rename")
            .and_then(|()| retry_windows(|| rename_to_missing(source, target)))
            .map(|()| None),
    }
}

/// A recorded name that this volume refuses may still exist on the original drive.
/// Only a regular file or a confirmed absence lets publication cleanup proceed.
pub fn regular_file(path: &Path) -> io::Result<bool> {
    assert_no_symlink(path)?;
    match entry(path) {
        Ok(entry) if entry.is_file() => Ok(true),
        Ok(_) => Err(invalid("expected a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // A disconnected drive can answer NotFound for every name.
            let parent = path.parent().ok_or_else(|| invalid("file has no parent"))?;
            if !fs::metadata(parent)?.is_dir() {
                return Err(invalid("expected a directory"));
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Both names came from a successful hard link. Pin that file across the
/// unlink and its Windows retries, including when the old name is reused.
fn unlink_link_source(source: &Path, target: &Path, point: &str) -> io::Result<()> {
    use super::{replace, witness};
    let linked = witness::path_fact(target)?.ok_or_else(replace::changed)?;
    super::drill::point(point)?;
    let still_linked = || {
        if !regular_file(target)?
            || witness::path_fact(target)?.as_ref() != Some(&linked)
            || witness::path_fact(source)?.as_ref() != Some(&linked)
        {
            return Err(replace::changed());
        }
        if witness::file_id(&linked).is_none() && !compare_names(source, target, true)? {
            return Err(replace::changed());
        }
        Ok(())
    };
    unlink(source, still_linked, "before-link-unlink")
}

/// Finish a previous keep only while both names still prove they are one file.
/// Unlike a fresh link, this needs the ordinary proof on every unlink attempt.
pub(super) fn finish_keep(source: &Path, kept: &Path) -> io::Result<()> {
    unlink(
        source,
        || {
            if is_proved_same_file(kept, source)? {
                Ok(())
            } else {
                Err(super::replace::changed())
            }
        },
        "before-link-unlink",
    )
}

/// A directory can take the name even after the check. Never descend into it.
pub fn remove_file(path: &Path) -> io::Result<()> {
    unlink(path, || Ok(()), "before-file-unlink")
}

fn unlink(path: &Path, check: impl Fn() -> io::Result<()>, point: &str) -> io::Result<()> {
    use super::{replace, witness};
    if !regular_file(path)? {
        return Ok(());
    }
    // Pin the version before retrying. A failed probe must not let a later occupant become the baseline.
    let before = if cfg!(windows) {
        witness::approval(path)?
    } else {
        None
    };
    let mut attempted = false;
    retry_windows(|| {
        if attempted {
            if !regular_file(path)? {
                return Ok(());
            }
            let prior = before.as_deref().ok_or_else(replace::changed)?;
            let now = witness::approval(path)?.ok_or_else(replace::changed)?;
            if witness::file_id(prior).is_none() || !witness::proves_unchanged(prior, &now) {
                return Err(replace::changed());
            }
        }
        attempted = true;
        check()?;
        super::drill::point(point)?;
        super::reach::still_wanted()?;
        let _step = super::reach::step(path);
        match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && !regular_file(path)? => Ok(()),
            result => result,
        }
    })
}

/// Removes one of our own files or folders; a missing path is not an error.
pub fn remove(path: &Path) -> io::Result<()> {
    let _write = super::gate::write()?;
    super::reach::still_wanted()?;
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            super::reach::still_wanted()?;
            let _step = super::reach::step(path);
            fs::remove_dir_all(path)
        }
        Ok(_) => {
            let _step = super::reach::step(path);
            retry_windows(|| fs::remove_file(path))
        }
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

/// Tells a full disk under the app's own `folder` from one a file is saved to.
pub(crate) fn name_full_disk(folder: &Path, error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => at(folder, error),
        _ => error,
    }
}

pub(crate) fn folder_of(error: &io::Error) -> Option<&Path> {
    let located = error.get_ref()?.downcast_ref::<Located>()?;
    Some(&located.folder)
}

/// The largest record of the store that a start reads. `--inspect-profile` has the same bound.
pub fn max_record() -> u64 {
    #[cfg(test)]
    if let Some(limit) = super::drill::testing::record_limit() {
        return limit;
    }
    512 * 1024 * 1024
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
/// name stays as given: a destination that is itself a link is refused at publication, as the old app does. Only the
/// second, short name that Windows can have for a file gives way to the long one, which a Save would lose.
pub fn resolve_destination(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
        return Ok(absolute);
    };
    #[cfg(windows)]
    let long = super::place::long_name(&absolute).ok().flatten();
    #[cfg(windows)]
    let name = long
        .as_deref()
        .filter(|long| long.to_lowercase() != name.to_string_lossy().to_lowercase())
        .map_or(name, std::ffi::OsStr::new);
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
