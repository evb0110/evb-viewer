//! Safe reads and updates of configuration files owned by other programs
//! (for example Codex's `config.toml`), outside EVB Viewer's private store.
//!
//! Every update follows symlinks to the real file, snapshots its bytes and
//! metadata, stages the new bytes in a sibling temporary file with preserved
//! permissions, compares both the link target and the on-disk snapshot right
//! before replacement, and retries if another program changed the file in the
//! meantime. Symlinks, permissions, and untouched bytes are preserved, and
//! read-only files, non-regular files, and symlink loops are refused.
use std::{
    collections::HashMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError, Weak},
    time::SystemTime,
};

const MAX_SYMLINK_HOPS: usize = 40;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 8;
const SNAPSHOT_RETRIES: usize = 3;

#[derive(Debug)]
pub enum Error {
    Refused(String),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(message) => f.write_str(message),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(_) => None,
            Self::Io(error) => Some(error),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a caller wants `update_file` to do with the current bytes on disk.
pub enum Edit<R> {
    /// Leave the file untouched and return `R`.
    Keep(R),
    /// Replace the file with `bytes` if it has not changed since the snapshot, then return `R`.
    Write { bytes: Vec<u8>, output: R },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mode: u32,
    len: u64,
    modified: Option<SystemTime>,
}

impl Identity {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            mode: meta.mode(),
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

struct Snapshot {
    bytes: Vec<u8>,
    identity: Identity,
    permissions: fs::Permissions,
}

impl Snapshot {
    fn matches(&self, other: &Self) -> bool {
        self.identity == other.identity && self.bytes == other.bytes
    }
}

enum ReadState {
    Missing,
    Present(Snapshot),
    Changed,
}

enum Commit {
    Done,
    Retry,
}

struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl TempGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Reads a foreign config file, following symlinks. Returns `Ok(None)` when the
/// file (or a dangling symlink's target) does not exist.
pub fn read_file(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    for _ in 0..MAX_ATTEMPTS {
        let target = resolve_target(path)?;
        match read_snapshot(&target)? {
            ReadState::Missing => return Ok(None),
            ReadState::Present(snapshot) => return Ok(Some(snapshot.bytes)),
            ReadState::Changed => continue,
        }
    }
    Err(Error::Refused(format!(
        "{} changed repeatedly while being read.",
        path.display()
    )))
}

/// Reads, transforms, and atomically replaces a foreign config file without
/// losing concurrent edits from other programs, keeping symlinks and permissions.
pub fn update_file<R>(
    path: &Path,
    mut edit: impl FnMut(Option<&[u8]>) -> Result<Edit<R>, String>,
) -> Result<R, Error> {
    for _ in 0..MAX_ATTEMPTS {
        let mut target = resolve_target(path)?;
        let snapshot = match read_snapshot(&target)? {
            ReadState::Missing => None,
            ReadState::Present(snapshot) => Some(snapshot),
            ReadState::Changed => continue,
        };
        let decision =
            edit(snapshot.as_ref().map(|s| s.bytes.as_slice())).map_err(Error::Refused)?;
        let (bytes, output) = match decision {
            Edit::Keep(output) => return Ok(output),
            Edit::Write { bytes, output } => (bytes, output),
        };
        if let Some(ref existing) = snapshot
            && existing.permissions.readonly()
        {
            return Err(Error::Refused(format!(
                "{} is read-only.",
                target.display()
            )));
        }
        if snapshot.is_none() {
            let parent = parent_dir(&target);
            fs::create_dir_all(parent)?;
            target = normalize_parent(target);
        }
        let mut temp = stage_sibling(&target, &bytes, snapshot.as_ref())?;
        #[cfg(test)]
        test_hooks::fire_before_replace(&target);
        let lock = commit_lock(&target);
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let target_now = resolve_target(path)?;
        if target_now != target {
            continue;
        }
        match commit_replace(&target, &mut temp, snapshot.as_ref())? {
            Commit::Done => return Ok(output),
            Commit::Retry => continue,
        }
    }
    Err(Error::Refused(format!(
        "{} was modified repeatedly by another program before it could be updated.",
        path.display()
    )))
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn normalize_parent(path: PathBuf) -> PathBuf {
    let Some(file_name) = path.file_name().map(ToOwned::to_owned) else {
        return path;
    };
    let parent = parent_dir(&path);
    match fs::canonicalize(parent) {
        Ok(canonical) => canonical.join(file_name),
        Err(_) => parent.join(file_name),
    }
}

fn resolve_target(path: &Path) -> Result<PathBuf, Error> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(Error::Refused(format!(
            "{} is not a file path.",
            path.display()
        )));
    }
    let mut current = path.to_path_buf();
    for hop in 0..=MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(normalize_parent(current));
            }
            Err(error) => return Err(Error::Io(error)),
            Ok(meta) if meta.file_type().is_symlink() => {
                if hop == MAX_SYMLINK_HOPS {
                    return Err(Error::Refused(format!(
                        "{} is a symlink loop.",
                        path.display()
                    )));
                }
                let link = fs::read_link(&current)?;
                current = if link.is_absolute() {
                    link
                } else {
                    parent_dir(&current).join(link)
                };
            }
            Ok(meta) if meta.file_type().is_file() => {
                return Ok(normalize_parent(current));
            }
            Ok(_) => {
                return Err(Error::Refused(format!(
                    "{} is not a regular file.",
                    current.display()
                )));
            }
        }
    }
    Err(Error::Refused(format!(
        "{} is a symlink loop.",
        path.display()
    )))
}

fn open_regular_read(target: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(target)
}

fn is_symlink_open_error(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn read_snapshot(target: &Path) -> Result<ReadState, Error> {
    for _ in 0..SNAPSHOT_RETRIES {
        let mut file = match open_regular_read(target) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ReadState::Missing),
            Err(error) if is_symlink_open_error(&error) => return Ok(ReadState::Changed),
            Err(error) => return Err(Error::Io(error)),
        };
        let before = file.metadata()?;
        if !before.file_type().is_file() {
            return Err(Error::Refused(format!(
                "{} is not a regular file.",
                target.display()
            )));
        }
        if before.len() > MAX_BYTES {
            return Err(Error::Refused(format!(
                "{} is larger than the {} MiB safety limit.",
                target.display(),
                MAX_BYTES / (1024 * 1024)
            )));
        }
        let mut bytes = Vec::with_capacity(before.len() as usize);
        Read::by_ref(&mut file)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::Refused(format!(
                "{} is larger than the {} MiB safety limit.",
                target.display(),
                MAX_BYTES / (1024 * 1024)
            )));
        }
        let after = file.metadata()?;
        let id_before = Identity::from_metadata(&before);
        let id_after = Identity::from_metadata(&after);
        if id_before == id_after && bytes.len() as u64 == after.len() {
            return Ok(ReadState::Present(Snapshot {
                bytes,
                identity: id_after,
                permissions: after.permissions(),
            }));
        }
    }
    Ok(ReadState::Changed)
}

fn random_suffix() -> io::Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn stage_sibling(
    target: &Path,
    bytes: &[u8],
    snapshot: Option<&Snapshot>,
) -> Result<TempGuard, Error> {
    let parent = parent_dir(target);
    let stem = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config");
    for _ in 0..8 {
        let temp_path = parent.join(format!(
            ".{stem}.{}.{}.tmp",
            std::process::id(),
            random_suffix()?
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&temp_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::Io(error)),
        };
        let guard = TempGuard {
            path: temp_path,
            armed: true,
        };
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = snapshot.map_or(0o600, |snap| snap.identity.mode & 0o777);
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        if let Some(snap) = snapshot {
            file.set_permissions(snap.permissions.clone())?;
        }
        evb_updater::sync_file(&file)?;
        drop(file);
        return Ok(guard);
    }
    Err(Error::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary file",
    )))
}

fn sync_parent_dir(target: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent_dir(target)) {
        let _ = evb_updater::sync_file(&dir);
    }
    #[cfg(not(unix))]
    let _ = target;
}

fn is_hard_link_unsupported(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EXDEV | libc::EMLINK)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn commit_replace(
    target: &Path,
    temp: &mut TempGuard,
    expected: Option<&Snapshot>,
) -> Result<Commit, Error> {
    match expected {
        None => match fs::hard_link(&temp.path, target) {
            Ok(()) => {
                let _ = fs::remove_file(&temp.path);
                temp.disarm();
                sync_parent_dir(target);
                Ok(Commit::Done)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Commit::Retry),
            Err(error) if is_hard_link_unsupported(&error) => match fs::symlink_metadata(target) {
                Ok(_) => Ok(Commit::Retry),
                Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
                    crate::store::fsio::retry_windows(|| fs::rename(&temp.path, target))?;
                    temp.disarm();
                    sync_parent_dir(target);
                    Ok(Commit::Done)
                }
                Err(meta_err) => Err(Error::Io(meta_err)),
            },
            Err(error) => Err(Error::Io(error)),
        },
        Some(expected) => match read_snapshot(target)? {
            ReadState::Present(current) if current.matches(expected) => {
                crate::store::fsio::retry_windows(|| fs::rename(&temp.path, target))?;
                temp.disarm();
                sync_parent_dir(target);
                Ok(Commit::Done)
            }
            ReadState::Present(_) | ReadState::Missing | ReadState::Changed => Ok(Commit::Retry),
        },
    }
}

type LockMap = Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>;

/// Serializes only the final compare-and-replace step per canonical target
/// within this process so concurrent in-process writers trigger the
/// compare-before-replace retry loop instead of racing on `rename`.
fn commit_lock(target: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<LockMap> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = guard.get(target).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(Mutex::new(()));
    guard.insert(target.to_path_buf(), Arc::downgrade(&lock));
    lock
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&Path)>;

    thread_local! {
        static BEFORE_REPLACE: RefCell<Option<Hook>> = RefCell::new(None);
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            BEFORE_REPLACE.with(|cell| {
                cell.borrow_mut().take();
            });
        }
    }

    pub(crate) fn on_before_replace(hook: impl FnMut(&Path) + 'static) -> Guard {
        BEFORE_REPLACE.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(hook));
        });
        Guard
    }

    pub(super) fn fire_before_replace(target: &Path) {
        BEFORE_REPLACE.with(|cell| {
            let hook = cell.borrow_mut().take();
            if let Some(mut hook) = hook {
                hook(target);
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn retries_when_another_program_edits_the_file_before_replace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "first = 1\n").unwrap();

        let injected = Arc::new(AtomicUsize::new(0));
        let hook_count = injected.clone();
        let _guard = test_hooks::on_before_replace(move |target| {
            if hook_count.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::write(target, "first = 1\nother = 2\n").unwrap();
            }
        });

        let mut seen = Vec::new();
        update_file(&path, |current| {
            let text = std::str::from_utf8(current.unwrap()).unwrap().to_owned();
            seen.push(text.clone());
            Ok(Edit::Write {
                bytes: format!("{text}ours = 3\n").into_bytes(),
                output: (),
            })
        })
        .unwrap();

        assert_eq!(seen, vec!["first = 1\n", "first = 1\nother = 2\n"]);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "first = 1\nother = 2\nours = 3\n"
        );
    }

    #[test]
    fn retries_when_another_program_creates_a_missing_file_before_replace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let injected = Arc::new(AtomicUsize::new(0));
        let hook_count = injected.clone();
        let _guard = test_hooks::on_before_replace(move |target| {
            if hook_count.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::write(target, "external = true\n").unwrap();
            }
        });

        let mut attempts = 0usize;
        update_file(&path, |current| {
            attempts += 1;
            let prefix = current
                .map(|b| std::str::from_utf8(b).unwrap())
                .unwrap_or("");
            Ok(Edit::Write {
                bytes: format!("{prefix}ours = true\n").into_bytes(),
                output: (),
            })
        })
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "external = true\nours = true\n"
        );
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[test]
    fn refuses_after_repeated_concurrent_modifications_and_cleans_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "v = 0\n").unwrap();

        let step = Arc::new(AtomicUsize::new(0));
        let hook_step = step.clone();
        let _guard = test_hooks::on_before_replace(move |target| {
            let n = hook_step.fetch_add(1, Ordering::SeqCst) + 1;
            fs::write(target, format!("v = {n}\n")).unwrap();
        });

        let err = update_file(&path, |current| {
            let text = std::str::from_utf8(current.unwrap()).unwrap();
            Ok(Edit::Write {
                bytes: format!("{text}ours = 1\n").into_bytes(),
                output: (),
            })
        })
        .unwrap_err();
        assert!(matches!(err, Error::Refused(_)), "{err:?}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("v = {MAX_ATTEMPTS}\n")
        );
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[test]
    fn refuses_directory_and_readonly_target() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        assert!(matches!(read_file(&folder), Err(Error::Refused(_))));
        assert!(matches!(
            update_file(&folder, |_| Ok(Edit::Write {
                bytes: b"x".to_vec(),
                output: (),
            })),
            Err(Error::Refused(_))
        ));

        let ro = dir.path().join("readonly.toml");
        fs::write(&ro, "keep = 1\n").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();

        let result = update_file(&ro, |_| {
            Ok(Edit::Write {
                bytes: b"changed = 2\n".to_vec(),
                output: (),
            })
        });
        assert!(matches!(result, Err(Error::Refused(_))));
        assert_eq!(fs::read_to_string(&ro).unwrap(), "keep = 1\n");

        // Keep returns Ok without failing on a read-only file.
        let kept = update_file(&ro, |_| Ok(Edit::Keep("unchanged"))).unwrap();
        assert_eq!(kept, "unchanged");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o600)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(&ro).unwrap().permissions();
            perms.set_readonly(false);
            fs::set_permissions(&ro, perms).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn preserves_chained_dangling_and_redirected_symlinks_and_private_new_files() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();

        // New regular file is created owner-only (0o600).
        let fresh = root.path().join("new-home").join("config.toml");
        update_file(&fresh, |current| {
            assert!(current.is_none());
            Ok(Edit::Write {
                bytes: b"fresh = true\n".to_vec(),
                output: (),
            })
        })
        .unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o777, 0o600);

        // Dangling symlink keeps the symlink and creates its target privately.
        let dangling_target = root.path().join("later").join("real.toml");
        let dangling_link = root.path().join("dangling.toml");
        symlink(Path::new("later/real.toml"), &dangling_link).unwrap();
        assert!(read_file(&dangling_link).unwrap().is_none());
        update_file(&dangling_link, |current| {
            assert!(current.is_none());
            Ok(Edit::Write {
                bytes: b"created = true\n".to_vec(),
                output: (),
            })
        })
        .unwrap();
        assert!(
            fs::symlink_metadata(&dangling_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(&dangling_target).unwrap(),
            "created = true\n"
        );
        assert_eq!(
            fs::metadata(&dangling_target).unwrap().mode() & 0o777,
            0o600
        );

        // Chained symlinks keep all links and target permissions.
        let real = root.path().join("chain-real.toml");
        fs::write(&real, "a = 1\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let hop2 = root.path().join("hop2.toml");
        let hop1 = root.path().join("hop1.toml");
        symlink("chain-real.toml", &hop2).unwrap();
        symlink("hop2.toml", &hop1).unwrap();
        update_file(&hop1, |current| {
            let text = std::str::from_utf8(current.unwrap()).unwrap();
            Ok(Edit::Write {
                bytes: format!("{text}b = 2\n").into_bytes(),
                output: (),
            })
        })
        .unwrap();
        assert!(
            fs::symlink_metadata(&hop1)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&hop2)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::metadata(&real).unwrap().mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(&real).unwrap(), "a = 1\nb = 2\n");

        // Redirected symlink mid-flight retries against the new target.
        let target_a = root.path().join("target-a.toml");
        let target_b = root.path().join("target-b.toml");
        fs::write(&target_a, "from = \"a\"\n").unwrap();
        fs::write(&target_b, "from = \"b\"\n").unwrap();
        let moving = root.path().join("moving.toml");
        symlink(&target_a, &moving).unwrap();
        let moved = Arc::new(AtomicUsize::new(0));
        let moving_hook = moving.clone();
        let target_b_hook = target_b.clone();
        let _guard = test_hooks::on_before_replace(move |_| {
            if moved.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = fs::remove_file(&moving_hook);
                symlink(&target_b_hook, &moving_hook).unwrap();
            }
        });
        update_file(&moving, |current| {
            let text = std::str::from_utf8(current.unwrap()).unwrap();
            Ok(Edit::Write {
                bytes: format!("{text}ours = true\n").into_bytes(),
                output: (),
            })
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&target_a).unwrap(), "from = \"a\"\n");
        assert_eq!(
            fs::read_to_string(&target_b).unwrap(),
            "from = \"b\"\nours = true\n"
        );

        // Symlink loop is refused.
        let loop_a = root.path().join("loop-a");
        let loop_b = root.path().join("loop-b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        assert!(matches!(read_file(&loop_a), Err(Error::Refused(_))));
        assert!(matches!(
            update_file(&loop_a, |_| Ok(Edit::Write {
                bytes: b"x".to_vec(),
                output: (),
            })),
            Err(Error::Refused(_))
        ));
    }
}
