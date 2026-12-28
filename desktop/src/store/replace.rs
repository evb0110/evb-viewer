//! Atomic replacement of a user's file, as `electron/utils/atomicReplace.ts` performs it.
//!
//! A Save keeps the displaced bytes at a backup path it owns: an exchange of the two names where the system
//! has one (`renameat2(RENAME_EXCHANGE)`, `renamex_np(RENAME_SWAP)`), otherwise a rename aside and a link
//! into place. Save As replaces in place. On Windows, where a reader that denies delete sharing can refuse the
//! one-call replacement, the fallback first writes a replacement journal, `<file>.evb-atomic-replace.json`,
//! naming the backup and witnesses of both files; recovery reads it before anything treats a missing
//! destination as new (section 10.2, power loss row).

use super::{access, drill, fsio, reach, witness};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const JOURNAL_VERSION: u64 = 1;
const SAMPLE_BYTES: u64 = 64 * 1024;

/// The check before displacement found the destination changed: the save is refused, nothing moved.
#[derive(Debug)]
pub struct DestinationChanged;

impl fmt::Display for DestinationChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the destination changed since it was last read or written")
    }
}

impl std::error::Error for DestinationChanged {}

pub fn changed() -> io::Error {
    io::Error::other(DestinationChanged)
}

pub fn is_changed(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<DestinationChanged>())
}

/// `makeSiblingTempPath`: `.<16 hex>.tmp` beside `target`.
pub fn sibling_temp(target: &Path) -> PathBuf {
    target
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!(".{}.tmp", fsio::random_hex(8)))
}

/// `SIBLING_TEMP_NAME`: the only kind of file beside a document that settling a save removes.
pub fn is_sibling_temp_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|hex| {
            hex.len() == 16
                && hex
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathState {
    File,
    Missing,
    Unsafe,
}

pub fn inspect(path: &Path) -> PathState {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => PathState::File,
        Err(error) if fsio::is_missing(&error) => PathState::Missing,
        _ => PathState::Unsafe,
    }
}

pub fn fsync_path(path: &Path) {
    let file = if cfg!(windows) {
        OpenOptions::new().read(true).write(true).open(path)
    } else {
        File::open(path)
    };
    if let Ok(file) = file {
        let _ = fsio::sync_file(&file);
    }
}

// ---- Journal snapshots (`originalPathSnapshot.ts`).

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    stat: witness::Stat,
    sample: String,
}

#[derive(Clone, Copy, Default)]
struct Match {
    allow_backup_metadata_change: bool,
    content_only: bool,
    ignore_identity: bool,
}

fn matches(left: &Snapshot, right: &Snapshot, options: Match) -> bool {
    let (l, r) = (&left.stat, &right.stat);
    (options.content_only
        || ((options.ignore_identity || (l.dev == r.dev && l.ino == r.ino))
            && l.mtime_ns == r.mtime_ns))
        && left.sample == right.sample
        && l.size == r.size
        && (options.content_only
            || options.allow_backup_metadata_change
            || (l.ctime_ns == r.ctime_ns && l.nlink == r.nlink))
}

/// `sampleFilePath`: SHA-256 over up to three 64 KiB samples, at the start, the middle and the end.
fn sample(file: &mut File, size: u64) -> io::Result<String> {
    let length = size.min(SAMPLE_BYTES);
    let last = size - length;
    let mut offsets = vec![0, last / 2, last];
    offsets.dedup();
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; length as usize];
    for offset in offsets {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buffer).map_err(|_| changed())?;
        hash.update(format!("{offset}:{length}:").as_bytes());
        hash.update(&buffer);
    }
    Ok(witness::hex(&hash.finalize()))
}

/// `capturePathSnapshot`: a regular file's identity and sampled content, unchanged while it was read.
pub fn capture(path: &Path) -> io::Result<Snapshot> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(changed());
    }
    let mut file = File::open(path)?;
    let before = witness::stat(&file)?;
    let sample = sample(&mut file, before.size)?;
    let after = witness::stat(&file)?;
    let before = Snapshot {
        stat: before,
        sample: sample.clone(),
    };
    let after = Snapshot {
        stat: after,
        sample,
    };
    let unchanged = Match {
        allow_backup_metadata_change: true,
        ..Match::default()
    };
    if !matches(&before, &after, unchanged) {
        return Err(changed());
    }
    Ok(after)
}

pub(super) fn snapshot_json(snapshot: &Snapshot) -> Value {
    let stat = &snapshot.stat;
    json!({
        "ctimeNs": stat.ctime_ns.to_string(),
        "deviceId": stat.dev.to_string(),
        "inode": stat.ino.to_string(),
        "linkCount": stat.nlink.to_string(),
        "mtimeNs": stat.mtime_ns.to_string(),
        "sampleSha256": snapshot.sample,
        "size": stat.size.to_string(),
    })
}

fn snapshot_from(value: &Value) -> Option<Snapshot> {
    let text = |key: &str| value.get(key)?.as_str();
    Some(Snapshot {
        stat: witness::Stat {
            ctime_ns: text("ctimeNs")?.parse().ok()?,
            dev: text("deviceId")?.parse().ok()?,
            ino: text("inode")?.parse().ok()?,
            nlink: text("linkCount")?.parse().ok()?,
            mtime_ns: text("mtimeNs")?.parse().ok()?,
            size: text("size")?.parse().ok()?,
        },
        sample: text("sampleSha256")?.to_string(),
    })
}

fn assert_matches(path: &Path, expected: &Snapshot, options: Match) -> io::Result<()> {
    match capture(path) {
        Ok(found) if matches(expected, &found, options) => Ok(()),
        Ok(_) => Err(changed()),
        Err(error) if fsio::is_missing(&error) || is_changed(&error) => Err(changed()),
        Err(error) => Err(error),
    }
}

// ---- The replacement journal.

pub fn journal_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".evb-atomic-replace.json");
    PathBuf::from(name)
}

fn remove_journal_file(path: &Path) -> io::Result<()> {
    let _step = reach::step(path);
    fsio::retry_windows(|| fs::remove_file(path))
}

fn remove_journal(destination: &Path) -> io::Result<()> {
    remove_journal_file(&journal_path(destination))
}

struct Journal {
    backup: PathBuf,
    destination: Snapshot,
    source: Snapshot,
}

fn is_owned_backup(destination: &Path, backup: &str) -> bool {
    let prefix = format!("{}.bak-", destination.to_string_lossy());
    backup.strip_prefix(&prefix).is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn read_journal(destination: &Path) -> io::Result<Option<Journal>> {
    let path = journal_path(destination);
    let bytes = match fsio::retry_windows(|| fs::read(&path)) {
        Ok(bytes) => bytes,
        Err(error) if fsio::is_missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the replacement journal is invalid: {}", path.display()),
        )
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let backup = value["backupPath"].as_str().ok_or_else(invalid)?;
    let valid = value["version"].as_u64() == Some(JOURNAL_VERSION)
        && value["sourcePath"].is_string()
        && value["destinationPath"].as_str() == Some(&destination.to_string_lossy())
        && is_owned_backup(destination, backup);
    let (Some(destination_snapshot), Some(source)) = (
        snapshot_from(&value["destinationSnapshot"]),
        snapshot_from(&value["sourceSnapshot"]),
    ) else {
        return Err(invalid());
    };
    if !valid {
        return Err(invalid());
    }
    Ok(Some(Journal {
        backup: PathBuf::from(backup),
        destination: destination_snapshot,
        source,
    }))
}

/// Whether both journals belong to one replacement. The backup's name is random.
pub(super) fn is_same_journal(one: &[u8], two: &[u8]) -> bool {
    let paths = |bytes| {
        let journal: Value = serde_json::from_slice(bytes).ok()?;
        Some(["destinationPath", "backupPath"].map(|key| journal[key].clone()))
    };
    match (paths(one), paths(two)) {
        (Some(one), Some(two)) => one == two,
        _ => one == two,
    }
}

/// `journal` with the identity of the copies instead of the files it was written for, or recovery
/// would refuse them. `copies` pairs each file with its copy.
pub(super) fn journal_of_copies(
    journal: &[u8],
    copies: &[(PathBuf, PathBuf)],
) -> io::Result<Vec<u8>> {
    let Ok(mut value) = serde_json::from_slice::<Value>(journal) else {
        return Ok(journal.to_vec());
    };
    for key in ["destinationSnapshot", "sourceSnapshot"] {
        let Some(mut snapshot) = snapshot_from(&value[key]) else {
            continue;
        };
        for (from, to) in copies {
            if let (Some(old), Some(new)) = (witness::path_stat(from)?, witness::path_stat(to)?)
                && (old.dev, old.ino) == (snapshot.stat.dev, snapshot.stat.ino)
                // Another file can have the number of one that is gone, and a changed one stays refused.
                && (old.size, old.mtime_ns) == (snapshot.stat.size, snapshot.stat.mtime_ns)
            {
                snapshot.stat = new;
                value[key] = snapshot_json(&snapshot);
                break;
            }
        }
    }
    Ok(serde_json::to_vec(&value)?)
}

/// `writeJsonAtomic`: the journal through a sibling temp file, as one line of JSON.
/// Check the same journal and backup ownership rules as recovery without
/// moving either file or deciding whether publication committed.
pub(super) fn inspect_journal(destination: &Path) -> io::Result<()> {
    if let Some(record) = read_journal(destination)? {
        fsio::assert_no_symlink(&record.backup)?;
    }
    Ok(())
}

fn write_journal(destination: &Path, value: &Value) -> io::Result<()> {
    use std::io::Write;

    let path = journal_path(destination);
    let temp = sibling_temp(&path);
    super::reach::still_wanted()?;
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let written = (|| {
        file.write_all(&bytes)?;
        fsio::sync_file(&file)?;
        drop(file);
        {
            let _step = reach::step(&path);
            fsio::retry_windows(|| fs::rename(&temp, &path))?;
        }
        fsio::sync_parent(&path);
        Ok(())
    })();
    if written.is_err() {
        let _ = remove_journal_file(&temp);
    }
    written
}

/// `recoverWindowsAtomicReplace`: finishes or undoes what an interrupted journaled replacement left. Never
/// overwrites a destination that holds neither recorded file. Answers whether a journal was there.
pub fn recover(destination: &Path) -> io::Result<bool> {
    let Some(journal) = read_journal(destination)? else {
        return Ok(false);
    };
    fsio::assert_no_symlink(destination)?;
    fsio::assert_no_symlink(&journal.backup)?;
    let unsafe_state = |what: &str, path: &Path| {
        io::Error::other(format!(
            "replacement recovery could not inspect {what} {}",
            path.display()
        ))
    };
    let (destination_state, backup_state) = (inspect(destination), inspect(&journal.backup));
    if destination_state == PathState::Unsafe {
        return Err(unsafe_state("destination", destination));
    }
    if backup_state == PathState::Unsafe {
        return Err(unsafe_state("backup", &journal.backup));
    }
    let content_only = Match {
        content_only: true,
        ..Match::default()
    };
    if destination_state == PathState::File {
        let fully_sampled = journal.source.stat.size <= 3 * SAMPLE_BYTES;
        let validate = |require_backup: bool| -> io::Result<bool> {
            if require_backup {
                if inspect(destination) != PathState::File {
                    return Err(io::Error::other(
                        "replacement recovery: the destination changed before backup cleanup",
                    ));
                }
                match inspect(&journal.backup) {
                    PathState::Missing => return Ok(false),
                    PathState::File => {}
                    PathState::Unsafe => return Err(unsafe_state("backup", &journal.backup)),
                }
                assert_matches(&journal.backup, &journal.destination, content_only)?;
            }
            let linked = require_backup
                && fsio::is_proved_same_file(destination, &journal.backup).unwrap_or(false);
            if !linked {
                let relaxed = Match {
                    allow_backup_metadata_change: true,
                    ignore_identity: fully_sampled,
                    ..Match::default()
                };
                let original = Match {
                    allow_backup_metadata_change: true,
                    ..Match::default()
                };
                assert_matches(destination, &journal.source, relaxed)
                    .or_else(|_| assert_matches(destination, &journal.destination, original))
                    .map_err(|_| {
                        io::Error::other(format!(
                            "replacement recovery refused to overwrite {}",
                            destination.display()
                        ))
                    })?;
            }
            Ok(true)
        };
        validate(backup_state == PathState::File)?;
        if backup_state == PathState::File {
            let mut attempt = 0;
            fsio::retry_windows(|| {
                if attempt > 0 && !validate(true)? {
                    return Ok(());
                }
                attempt += 1;
                drill::point("journal-backup-checked")?;
                // The looks above can have waited for the drive.
                reach::still_wanted()?;
                let _step = reach::step(&journal.backup);
                fs::remove_file(&journal.backup)
            })?;
        }
        remove_journal(destination)?;
        return Ok(true);
    }
    if backup_state != PathState::File {
        return Err(io::Error::other(format!(
            "replacement recovery is missing its owned backup for {}",
            destination.display()
        )));
    }
    assert_matches(&journal.backup, &journal.destination, content_only)?;
    fsio::move_to_missing(&journal.backup, destination, false)?;
    assert_matches(destination, &journal.destination, content_only)?;
    remove_journal(destination)?;
    Ok(true)
}

/// Runs `read`, and if `path`, one of our own files, is missing settles a present replacement journal before reading once
/// more. A journal that cannot be settled returns an `ErrorKind::Other` error so callers treat the
/// file as unreadable, never as missing or damaged content. Files that are not missing are
/// untouched.
pub fn read_recovered<T>(
    path: &Path,
    mut read: impl FnMut() -> io::Result<T>,
) -> io::Result<Option<T>> {
    match read() {
        Ok(value) => Ok(Some(value)),
        Err(error) if fsio::is_missing(&error) => {
            let recovered = super::gate::write().and_then(|_write| recover(path));
            if !recovered.map_err(io::Error::other)? {
                return Ok(None);
            }
            match read() {
                Ok(value) => Ok(Some(value)),
                Err(error) if fsio::is_missing(&error) => Ok(None),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

// ---- Replacement.

/// Gives the staged copy the replaced file's permissions and makes its bytes durable.
fn prepare(
    temp: &Path,
    destination: &Path,
    target: &Target<'_>,
) -> io::Result<Option<access::Kept>> {
    let kept = match target {
        Target::Cache => None,
        _ => Some(access::keep(destination, temp)?),
    };
    let file = if cfg!(windows) {
        fsio::retry_windows(|| OpenOptions::new().read(true).write(true).open(temp))?
    } else {
        File::open(temp)?
    };
    fsio::sync_file(&file)?;
    Ok(kept)
}

/// What an `exchange` did, as the two names show it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Exchange {
    /// Nothing moved: the system has no such call here, or it failed.
    Refused,
    Swapped,
    /// The volume renamed the staged file over the destination, and the file there is gone.
    Overwrote,
}

/// Swaps two names in one step.
pub(crate) fn exchange(
    temp: &Path,
    destination: &Path,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<Exchange> {
    let staged = witness::path_fact(temp).ok().flatten();
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (Ok(from), Ok(to)) = (
            CString::new(temp.as_os_str().as_bytes()),
            CString::new(destination.as_os_str().as_bytes()),
        ) else {
            return Ok(Exchange::Refused);
        };
        #[cfg(target_vendor = "apple")]
        if !evb_updater::macos::can_swap(destination) {
            return Ok(Exchange::Refused);
        }
        // The looks above can have waited for the drive.
        if super::reach::still_wanted().is_err() {
            return Ok(Exchange::Refused);
        }
        let _ = drill::point("s4-swap");
        check()?;
        #[cfg(target_os = "linux")]
        // SAFETY: both arguments are valid NUL-terminated paths that outlive the call.
        let _ = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        };
        #[cfg(target_vendor = "apple")]
        // SAFETY: both arguments are valid NUL-terminated paths that outlive the call.
        let _ = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    let _ = (destination, check);
    // What happened is read from the names, whatever the call reported.
    let fact = |path| witness::path_fact(path).ok().flatten();
    let left = fact(temp);
    if staged.is_none() || left == staged {
        return Ok(Exchange::Refused);
    }
    let installed = fact(destination);
    if left.is_none()
        && inspect(temp) == PathState::Missing
        && (installed == staged || witness::renumbered(installed.as_deref(), staged.as_deref()))
    {
        return Ok(Exchange::Overwrote);
    }
    Ok(Exchange::Swapped)
}

fn is_windows_fallback(error: &io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)))
}

/// Retries a rename that has not displaced anything yet, checking the destination again before each retry.
fn retry_before_displacement(
    mut operation: impl FnMut() -> io::Result<()>,
    assert_current: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let mut attempt = 0;
    fsio::retry_windows(|| {
        if attempt > 0 {
            assert_current()?;
        }
        attempt += 1;
        operation()
    })
}

pub enum Target<'a> {
    Any,
    /// A replaceable model cache keeps the staged file's usable permissions.
    Cache,
    Missing,
    /// As `Missing`, and only on a volume that itself refuses to replace a file.
    New,
    /// As `New`, for a name that no earlier step can have used. Nothing is recovered there: what stands beside it
    /// is of one that found the new file.
    Fresh,
    BackUp(&'a Path, &'a dyn Fn() -> io::Result<()>),
}

/// What `atomic_replace` leaves at the destination.
pub struct Replaced {
    /// The file lost access rights of its own, which its volume refused to keep.
    pub lost_rights: bool,
    pub stamp: Stamp,
}

/// The `witness::approval` of the new file, taken before anything else follows the swap. `None` where it cannot
/// be read.
pub struct Stamp(Option<String>);

impl Stamp {
    fn take(destination: &Path) -> Self {
        Self(witness::approval(destination).ok().flatten())
    }

    pub fn proves(&self, now: &str) -> bool {
        self.0
            .as_deref()
            .is_some_and(|stamp| witness::proves_unchanged(stamp, now))
    }

    /// Runs `change`, which answers whether it changed the new file, and takes the stamp again. A change of
    /// another program before it stays one the stamp does not prove.
    pub fn renew<E>(
        &mut self,
        destination: &Path,
        change: impl FnOnce() -> Result<bool, E>,
    ) -> Result<(), E> {
        let is_unchanged = Self::take(destination).0 == self.0;
        if change()? && is_unchanged {
            *self = Self::take(destination);
        }
        Ok(())
    }
}

/// `atomicReplace`: installs `temp` at `destination`. `BackUp` retains the replaced file, unless the volume
/// answered a swap but lost that file: then nothing is at the backup path.
/// `assert_current` runs after the staged bytes are durable and before anything is displaced.
pub fn atomic_replace(
    temp: &Path,
    destination: &Path,
    target: Target<'_>,
    assert_current: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<Replaced> {
    fsio::assert_no_symlink(temp)?;
    fsio::assert_no_symlink(destination)?;
    if cfg!(windows) && !matches!(target, Target::Fresh) {
        recover(destination)?;
    }
    let mut kept = prepare(temp, destination, &target)?;
    // Another program may restrict the file until it is replaced: while the check reads the staged bytes,
    // and again until the swap.
    let mut follow = |replaced: &Path, staged: &Path| match &mut kept {
        Some(kept) => kept
            .follow(replaced, staged)
            .map(|changed| (changed, kept.lost)),
        None => Ok((false, false)),
    };
    // Keep the identity of the file whose bytes are checked across the rename.
    let staged_file =
        (!matches!(target, Target::Cache | Target::Any)).then(|| witness::open_for_metadata(temp));
    let installed_stamp = || match &staged_file {
        Some(Ok(file)) => Stamp(witness::approval_of_file(file).ok()),
        Some(Err(_)) => Stamp(None),
        None => Stamp::take(destination),
    };
    assert_current()?;
    drill::point("s4-checked")?;
    let (_, mut lost_rights) = follow(destination, temp)?;
    let installed = |lost_rights| {
        let stamp = installed_stamp();
        if matches!(target, Target::Cache) {
            fsio::sync_parent(destination);
        } else {
            fsio::sync_install(destination)?;
        }
        Ok(Replaced { lost_rights, stamp })
    };
    if matches!(target, Target::Missing) {
        match fsio::move_to_new(temp, destination) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(changed()),
            result => result?,
        }
        return installed(lost_rights);
    }
    if matches!(target, Target::New | Target::Fresh) {
        if let Err(error) = fsio::create_from(temp, destination) {
            log::warn!("The volume did not create the file: {error}");
            return Err(changed());
        }
        return installed(lost_rights);
    }
    if let Target::BackUp(backup, check) = target {
        fsio::assert_no_symlink(backup)?;
        let staged = witness::path_fact(temp)?;
        let exchanged = if !cfg!(windows) && drill::point("s4-exchange").is_ok() {
            exchange(temp, destination, check)?
        } else {
            Exchange::Refused
        };
        if exchanged == Exchange::Overwrote {
            log::warn!("The volume renamed over the replaced file instead of swapping it");
            return installed(lost_rights);
        }
        if exchanged == Exchange::Swapped {
            let mut stamp = installed_stamp();
            let set_aside = drill::point("s4-exchanged")
                .and_then(|()| {
                    stamp.renew(destination, || {
                        let (changed, lost) = follow(temp, destination)?;
                        lost_rights = lost;
                        io::Result::Ok(changed)
                    })
                })
                .and_then(|()| fsio::move_to_missing(temp, backup, false));
            if let Err(error) = set_aside {
                // Swap back, unless another program has replaced the new file: then both stay as they are.
                if inspect(temp) == PathState::File
                    && staged.is_some()
                    && witness::path_fact(destination).ok() == Some(staged)
                {
                    let _ = exchange(temp, destination, &|| Ok(()));
                }
                return Err(error);
            }
            fsync_path(backup);
            fsio::sync_install(destination)?;
            return Ok(Replaced { lost_rights, stamp });
        }
        retry_before_displacement(
            || {
                drill::point("s4-displace")?;
                check()?;
                fs::rename(destination, backup)
            },
            assert_current,
        )?;
        fsync_path(backup);
        drill::point("s4-displaced")?;
        (_, lost_rights) = follow(backup, temp)?;
        fsio::move_to_missing(temp, destination, false)?;
        return installed(lost_rights);
    }
    let in_place = drill::point("s4-in-place")
        .and_then(|()| retry_before_displacement(|| fs::rename(temp, destination), assert_current));
    match in_place {
        Ok(()) => installed(lost_rights),
        Err(error)
            if (is_windows_fallback(&error) || drill::is_forced(&error))
                && inspect(destination) == PathState::File =>
        {
            journaled_replace(temp, destination, assert_current, error)?;
            installed(lost_rights)
        }
        Err(error) => Err(error),
    }
}

/// The Windows fallback: record the journal, move the destination aside, link the staged copy into place.
fn journaled_replace(
    temp: &Path,
    destination: &Path,
    assert_current: &mut dyn FnMut() -> io::Result<()>,
    error: io::Error,
) -> io::Result<()> {
    let (Ok(destination_snapshot), Ok(source_snapshot)) = (capture(destination), capture(temp))
    else {
        return Err(error);
    };
    let backup = PathBuf::from(format!(
        "{}.bak-{}",
        destination.to_string_lossy(),
        fsio::random_hex(8)
    ));
    write_journal(
        destination,
        &json!({
            "version": JOURNAL_VERSION,
            "sourcePath": temp.to_string_lossy(),
            "destinationPath": destination.to_string_lossy(),
            "backupPath": backup.to_string_lossy(),
            "destinationSnapshot": snapshot_json(&destination_snapshot),
            "sourceSnapshot": snapshot_json(&source_snapshot),
        }),
    )?;
    let promoted = (|| {
        assert_current()?;
        retry_before_displacement(|| fs::rename(destination, &backup), assert_current)?;
        drill::point("s4-journal-displaced")?;
        fsio::move_to_missing(temp, destination, true)
    })();
    if let Err(promotion) = promoted {
        match (inspect(&backup), inspect(destination)) {
            (PathState::Missing, PathState::File) => {
                let _ = remove_journal(destination);
            }
            (PathState::Unsafe, _) | (_, PathState::Unsafe) => {}
            _ => {
                if let Err(restore) = recover(destination) {
                    return Err(io::Error::other(format!(
                        "replacement failed and its backup was not restored for {}: {promotion}; \
                         restore: {restore}; backup kept at {}",
                        destination.display(),
                        backup.display()
                    )));
                }
            }
        }
        return Err(promotion);
    }
    if inspect(destination) != PathState::File {
        return Err(io::Error::other(format!(
            "{} is missing after its replacement",
            destination.display()
        )));
    }
    fsio::sync_parent(destination);
    if fsio::remove_on_drive(&backup).is_ok() {
        // Never a folder that took the name.
        let _ = remove_journal(destination);
    }
    Ok(())
}

/// Simulates a power cut during Electron 0.1.637's journaled Windows atomic replace
/// (`electron/utils/atomicReplace.ts`): writes the exact v1 journal beside `destination`,
/// then renames `destination` to its owned `.bak-<16 hex>` backup before the staged file moves in.
#[cfg(test)]
pub(crate) fn write_cut_01637_replace(
    destination: &Path,
    old_bytes: &[u8],
    new_bytes: &[u8],
) -> (PathBuf, PathBuf) {
    let parent = destination.parent().expect("parent dir");
    fs::create_dir_all(parent).unwrap();
    let staged = parent.join(".0123456789abcdef.tmp");
    let backup = PathBuf::from(format!(
        "{}.bak-0123456789abcdef",
        destination.to_string_lossy()
    ));
    let journal = journal_path(destination);
    fs::write(destination, old_bytes).unwrap();
    fs::write(&staged, new_bytes).unwrap();
    let snapshot_of = |path: &Path, bytes: &[u8]| {
        let stat = witness::path_stat(path).unwrap().unwrap();
        assert!(bytes.len() as u64 <= SAMPLE_BYTES);
        let mut hasher = Sha256::new();
        hasher.update(format!("0:{}:", bytes.len()).as_bytes());
        hasher.update(bytes);
        json!({
            "ctimeNs": stat.ctime_ns.to_string(),
            "deviceId": stat.dev.to_string(),
            "inode": stat.ino.to_string(),
            "linkCount": stat.nlink.to_string(),
            "mtimeNs": stat.mtime_ns.to_string(),
            "sampleSha256": witness::hex(&hasher.finalize()),
            "size": stat.size.to_string(),
        })
    };
    let record = json!({
        "version": 1,
        "sourcePath": staged.to_string_lossy(),
        "destinationPath": destination.to_string_lossy(),
        "backupPath": backup.to_string_lossy(),
        "destinationSnapshot": snapshot_of(destination, old_bytes),
        "sourceSnapshot": snapshot_of(&staged, new_bytes),
    });
    fs::write(&journal, format!("{record}\n")).unwrap();
    fs::rename(destination, &backup).unwrap();
    (backup, journal)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn atomic_replace_accepts_232_to_241_byte_basenames_on_unix() {
        let dir = crate::store::testing::scratch("long-basename-replace");
        for total_len in [231usize, 232, 240, 241] {
            let stem = "a".repeat(total_len - 4);
            let name = format!("{stem}.pdf");
            assert_eq!(name.len(), total_len);
            let dest = dir.join(&name);
            let temp = dir.join(format!(".staged-{total_len}.tmp"));
            let payload = format!("payload-{total_len}");
            fs::write(&temp, payload.as_bytes()).unwrap();
            atomic_replace(&temp, &dest, Target::Any, &mut || Ok(()))
                .unwrap_or_else(|err| panic!("len {total_len} failed: {err}"));
            assert_eq!(fs::read(&dest).unwrap(), payload.as_bytes());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ocr_p10_repair_cache_uses_staged_mode_but_document_keeps_destination_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for (target, old_mode, expected) in
            [(Target::Any, 0o640, 0o640), (Target::Cache, 0o0, 0o600)]
        {
            let destination = dir.path().join("file");
            let temp = dir.path().join("staged");
            fs::write(&destination, b"old").unwrap();
            fs::write(&temp, b"new").unwrap();
            fs::set_permissions(&destination, fs::Permissions::from_mode(old_mode)).unwrap();
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).unwrap();
            atomic_replace(&temp, &destination, target, &mut || Ok(())).unwrap();
            assert_eq!(fs::read(&destination).unwrap(), b"new");
            assert_eq!(
                fs::metadata(&destination).unwrap().permissions().mode() & 0o7777,
                expected
            );
        }
    }
}

#[cfg(test)]
mod journal_tests {
    use super::*;
    use crate::store::drill::testing as hooks;

    #[test]
    fn write_journal_keeps_an_existing_temp_file_and_cleans_its_own() {
        let dir = crate::store::testing::scratch("journal-temp-collision");
        let dest = dir.join("Book.pdf");
        let journal = journal_path(&dest);
        fsio::FIXED_HEX.set(Some(0xaa));
        let temp = sibling_temp(&journal);
        fs::write(&temp, b"stranger-journal-temp").unwrap();
        let err = write_journal(&dest, &json!({"version": 1})).unwrap_err();
        fsio::FIXED_HEX.set(None);
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&temp).unwrap(), b"stranger-journal-temp");
        assert!(!journal.exists());

        fs::remove_file(&temp).unwrap();
        fsio::FIXED_HEX.set(Some(0xbb));
        let own_temp = sibling_temp(&journal);
        hooks::on("full-sync", || Err(io::Error::other(drill::Forced)));
        let err = write_journal(&dest, &json!({"version": 1}));
        hooks::clear();
        fsio::FIXED_HEX.set(None);
        assert!(err.is_err());
        assert!(!own_temp.exists());
        assert!(!journal.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
