//! Compare-and-replace for another program's configuration. The store and
//! profile locks do not cover this file: Stable and Next share its directory.
use crate::store::{access, attributes, fsio, replace, witness};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::Backup;

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Home,
    Invalid,
    Disabled,
    Manual,
    Conflict(String),
    #[cfg(windows)]
    Recovery(Box<Backup>),
    ReadOnly,
    Linked,
    Changed,
    Unsafe,
    Unconfirmed,
}

impl Error {
    pub fn message(&self, strings: &crate::shell::catalog::Strings) -> String {
        let key = match self {
            Self::Disabled => "settings.agentMcpDisabled",
            Self::Manual => "settings.agentMcpManual",
            #[cfg(windows)]
            Self::Recovery(backup) => {
                return strings
                    .text("settings.agentMcpRecovery")
                    .replace("{file}", &backup.name());
            }
            Self::Conflict(name) => {
                return strings
                    .text("settings.agentMcpConflict")
                    .replace("{file}", name);
            }
            Self::Home => "settings.agentMcpHome",
            Self::Invalid => "settings.agentMcpInvalid",
            Self::ReadOnly => "settings.agentMcpReadOnly",
            Self::Linked => "settings.agentMcpLinked",
            Self::Changed => "settings.agentMcpChanged",
            Self::Unsafe => "settings.agentMcpUnsafe",
            Self::Unconfirmed => "settings.agentMcpUnconfirmed",
        };
        strings.text(key).to_owned()
    }
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Unsafe
    }
}

pub enum Edit<R> {
    Keep(R),
    Write { bytes: Vec<u8>, output: R },
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn resolve_target(path: &Path) -> Result<PathBuf, Error> {
    let mut current = path.to_owned();
    for _ in 0..=40 {
        let name = current.file_name().ok_or(Error::Unsafe)?;
        let dir = parent(&current);
        let canonical = match fs::canonicalize(dir) {
            Ok(dir) => dir.join(name),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e.into()),
        };
        match fs::symlink_metadata(&canonical) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(canonical),
            Err(e) => return Err(e.into()),
            #[cfg(windows)]
            Ok(meta) if windows::reparse(&meta) => return Err(Error::Unsafe),
            Ok(meta) if meta.is_file() => return Ok(canonical),
            Ok(meta) if meta.is_symlink() => {
                current = parent(&canonical).join(fs::read_link(&canonical)?)
            }
            _ => return Err(Error::Unsafe),
        }
    }
    Err(Error::Unsafe)
}

fn open(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    #[cfg(windows)]
    if windows::reparse(&file.metadata()?) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

struct Snapshot {
    bytes: Vec<u8>,
    stat: witness::Stat,
    file: File,
}

fn snapshot(target: &Path) -> Result<Option<Snapshot>, Error> {
    let mut file = match open(target, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let stat = witness::stat(&file)?;
    if !file.metadata()?.is_file() || stat.size > MAX_BYTES {
        return Err(Error::Unsafe);
    }
    let mut bytes = Vec::with_capacity(stat.size as usize);
    Read::by_ref(&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if stat != witness::stat(&file)? || stat.size != bytes.len() as u64 {
        return Err(Error::Changed);
    }
    Ok(Some(Snapshot { bytes, stat, file }))
}

pub fn read_file(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    let target = resolve_target(path)?;
    #[cfg(windows)]
    let _lock = {
        if !parent(&target).try_exists()? {
            return Ok(None);
        }
        let dir = witness::open_for_metadata(parent(&target))?;
        let lock = writer_lock(&dir)?;
        if resolve_target(path)? != target || !same_file(&dir, parent(&target))? {
            return Err(Error::Changed);
        }
        windows::check_backup(&target)?;
        lock
    };
    Ok(snapshot(&target)?.map(|s| s.bytes))
}

impl Snapshot {
    fn writable(&self, target: &Path) -> Result<(), Error> {
        if self.stat.nlink > 1 {
            return Err(Error::Linked);
        }
        let meta = self.file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o200 == 0 {
                return Err(Error::ReadOnly);
            }
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt;
            if meta.st_flags()
                & (libc::UF_IMMUTABLE | libc::SF_IMMUTABLE | libc::UF_APPEND | libc::SF_APPEND)
                != 0
            {
                return Err(Error::ReadOnly);
            }
        }
        if meta.permissions().readonly()
            || open(target, true).is_err()
            || access::assert_removable(target).is_err()
        {
            return Err(Error::ReadOnly);
        }
        Ok(())
    }

    fn matches(&self, path: &Path, displaced: bool) -> Result<bool, Error> {
        let Some(now) = snapshot(path)? else {
            return Ok(false);
        };
        let mut stat = now.stat;
        // A rename changes ctime. The displaced file's rights are checked separately.
        if displaced {
            stat.ctime_ns = self.stat.ctime_ns;
        }
        Ok(stat == self.stat && now.bytes == self.bytes)
    }
}

fn rights(file: &File, path: &Path) -> io::Result<impl PartialEq + use<>> {
    Ok((
        access::exact(file, path)?,
        #[cfg(unix)]
        attributes::exact(file)?,
    ))
}

fn same_rights(from: &Path, to: &Path) -> Result<bool, Error> {
    Ok(rights(&open(from, false)?, from)? == rights(&open(to, false)?, to)?)
}

fn same_file(file: &File, path: &Path) -> io::Result<bool> {
    let id = witness::stat(file)?;
    Ok(id.ino != 0
        && witness::path_stat(path)?.is_some_and(|now| now.dev == id.dev && now.ino == id.ino))
}

// Like the store lock, the OS releases this File lock on process exit. Lock
// the directory on Unix so replacing the target never changes the lock.
#[cfg(unix)]
fn writer_lock(dir: &File) -> io::Result<File> {
    let lock = dir.try_clone()?;
    lock.lock()?;
    Ok(lock)
}
#[cfg(windows)]
fn writer_lock(_dir: &File) -> io::Result<File> {
    let base = dirs::data_local_dir()
        .ok_or(io::ErrorKind::NotFound)?
        .join("EVB Viewer");
    fs::create_dir_all(&base)?;
    let path = base.join("codex-config.lock");
    fsio::assert_no_symlink(&path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.lock()?;
    Ok(lock)
}

// Only an uninstalled stage retains its own file id under this name. After
// exchange the same name may hold somebody else's displaced edits. Never
// reclaim those by name, age or process id.
fn stage_name(stat: witness::Stat) -> String {
    format!(".evb-mcp-{:x}-{:x}.stage", stat.dev, stat.ino)
}

fn clear_interrupted(target: &Path) -> io::Result<()> {
    for entry in fs::read_dir(parent(target))? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(".evb-mcp-")
            || !name.to_string_lossy().ends_with(".stage")
            || entry.path() == target
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let file = open(&entry.path(), false)?;
        let stat = witness::stat(&file)?;
        if stat.nlink == 1 && stat.ino != 0 && name == std::ffi::OsStr::new(&stage_name(stat)) {
            fsio::retry_windows(|| fs::remove_file(entry.path()))?;
        }
    }
    Ok(())
}

struct Stage {
    #[cfg(unix)]
    dir: File,
    path: PathBuf,
    #[cfg(unix)]
    file: File,
    #[cfg(windows)]
    id: witness::Stat,
    ours: bool,
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.ours {
            return;
        }
        #[cfg(unix)]
        if self.discard().is_err() {
            let _ = self.file.set_len(0);
        }
        #[cfg(windows)]
        if fsio::retry_windows(|| {
            if self.still_staged()? {
                fs::remove_file(&self.path)?;
            }
            Ok(())
        })
        .is_err()
            && let Ok(file) = open(&self.path, true)
            && self.owns(&file).unwrap_or(false)
        {
            let _ = file.set_len(0);
        }
    }
}

impl Stage {
    // A second save during rollback can give the draft inode to the editor.
    // Move the displaced name outside interrupted-stage cleanup *before* swapping back.
    #[cfg(unix)]
    fn protect(&mut self, dir: &File) -> Result<(), Error> {
        if !same_file(dir, parent(&self.path)).unwrap_or(false) {
            return Err(self.conflict());
        }
        let recovery = self.path.with_extension("conflict");
        fsio::rename_to_missing(&self.path, &recovery).map_err(|_| self.conflict())?;
        self.path = recovery;
        Ok(())
    }

    #[cfg(unix)]
    fn conflict(&self) -> Error {
        Error::Conflict(
            self.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        )
    }

    #[cfg(unix)]
    fn discard(&self) -> io::Result<()> {
        use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
        let fd = self.dir.as_raw_fd();
        let name = std::ffi::CString::new(
            self.path
                .file_name()
                .ok_or(io::ErrorKind::InvalidInput)?
                .as_bytes(),
        )?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the directory is open and the NUL-terminated name and writable stat outlive the call.
        if unsafe {
            libc::fstatat(
                fd,
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Ok(());
        }
        // SAFETY: fstatat succeeded and initialized stat.
        let found = unsafe { stat.assume_init() };
        let id = witness::stat(&self.file)?;
        if found.st_ino != id.ino {
            return Ok(());
        }
        // SAFETY: the name refers to our stage inside the still-open directory.
        if unsafe { libc::unlinkat(fd, name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(windows)]
    fn owns(&self, file: &File) -> io::Result<bool> {
        let now = witness::stat(file)?;
        Ok(now.dev == self.id.dev && now.ino == self.id.ino && now.nlink == 1)
    }

    fn still_staged(&self) -> io::Result<bool> {
        #[cfg(unix)]
        {
            same_file(&self.file, &self.path)
        }
        #[cfg(windows)]
        {
            self.owns(&open(&self.path, false)?)
        }
    }

    fn new(_dir: &File, target: &Path, bytes: &[u8], existing: bool) -> Result<Self, Error> {
        let path = replace::sibling_temp(target);
        let mut file =
            fsio::private_file(OpenOptions::new().create_new(true).read(true).write(true))
                .open(&path)?;
        let stat = witness::stat(&file)?;
        let mut stage = Self {
            #[cfg(unix)]
            dir: _dir.try_clone()?,
            #[cfg(unix)]
            file: file.try_clone()?,
            #[cfg(windows)]
            id: stat,
            path,
            ours: true,
        };
        if stat.ino == 0 || stat.nlink != 1 {
            return Err(Error::Unsafe);
        }
        let named = parent(target).join(stage_name(stat));
        if named == target {
            return Err(Error::Unsafe);
        }
        fsio::rename_to_missing(&stage.path, &named)?;
        stage.path = named;
        if existing {
            if access::keep(target, &stage.path)?.lost {
                return Err(Error::Unsafe);
            }
            attributes::keep(target, &stage.path);
            if !same_rights(target, &stage.path)? {
                return Err(Error::Unsafe);
            }
        }
        #[cfg(unix)]
        if !existing {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(Error::Unsafe);
            }
        }
        file.write_all(bytes)?;
        evb_updater::sync_file(&file)?;
        // ReplaceFileW needs exclusive access to the replacement.
        drop(file);
        if existing && !same_rights(target, &stage.path)? {
            return Err(Error::Unsafe);
        }
        Ok(stage)
    }
}

fn confirm(dir: &File) -> Result<(), Error> {
    #[cfg(unix)]
    if let Err(e) = crate::store::drill::point("config-directory-sync")
        .and_then(|()| evb_updater::sync_file(dir))
        && e.kind() != io::ErrorKind::Unsupported
        && !matches!(
            e.raw_os_error(),
            Some(libc::EINVAL | libc::ENOTTY | libc::ENOSYS | libc::ENOTSUP)
        )
    {
        return Err(Error::Unconfirmed);
    }
    #[cfg(windows)]
    let _ = dir; // Windows has no directory flush. The staged file was synced.
    Ok(())
}

pub fn update_file<R>(
    path: &Path,
    mut edit: impl FnMut(Option<&[u8]>) -> Result<Edit<R>, Error>,
) -> Result<R, Error> {
    for _ in 0..MAX_ATTEMPTS {
        let mut target = resolve_target(path)?;
        if !parent(&target).try_exists()? {
            if let Edit::Keep(output) = edit(None)? {
                return Ok(output);
            }
            fs::create_dir_all(parent(&target))?;
            target = resolve_target(path)?;
        }
        let dir = witness::open_for_metadata(parent(&target))?;
        let _lock = writer_lock(&dir)?;
        if resolve_target(path)? != target || !same_file(&dir, parent(&target))? {
            continue;
        }
        #[cfg(windows)]
        windows::check_backup(&target)?;
        clear_interrupted(&target)?;
        let expected = match snapshot(&target) {
            Err(Error::Changed) => continue,
            state => state?,
        };
        let (bytes, output) = match edit(expected.as_ref().map(|s| s.bytes.as_slice()))? {
            Edit::Keep(output) => return Ok(output),
            Edit::Write { bytes, output } => (bytes, output),
        };
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::Unsafe);
        }
        if let Some(old) = &expected {
            old.writable(&target)?;
        }
        let mut stage = Stage::new(&dir, &target, &bytes, expected.is_some())?;
        #[cfg(test)]
        test_hooks::fire_before_replace(&target);
        let current = || -> Result<bool, Error> {
            if resolve_target(path)? != target
                || !same_file(&dir, parent(&target))?
                || !stage.still_staged()?
            {
                return Ok(false);
            }
            match &expected {
                Some(old) => old.matches(&target, false),
                None => Ok(!target.try_exists()?),
            }
        };
        if let Some(old) = &expected {
            #[cfg(windows)]
            {
                if !windows::install(&target, old, &stage, &bytes, current)? {
                    continue;
                }
                stage.ours = false;
            }
            #[cfg(unix)]
            {
                let draft_rights = rights(&stage.file, &stage.path)?;
                if !current()? {
                    continue;
                }
                match replace::exchange(&stage.path, &target) {
                    replace::Exchange::Refused => return Err(Error::Manual),
                    replace::Exchange::Overwrote => {
                        stage.ours = false;
                        return Err(Error::Unconfirmed);
                    }
                    replace::Exchange::Swapped => stage.ours = false,
                }
                let draft = |at: &Path, file: &File| {
                    same_file(file, at).unwrap_or(false)
                        && matches!(rights(file, at), Ok(r) if r == draft_rights)
                        && matches!(snapshot(at), Ok(Some(now)) if now.bytes == bytes && now.stat.nlink == 1)
                };
                let original = |at: &Path| {
                    matches!(rights(&old.file, at), Ok(r) if r == draft_rights)
                        && matches!(old.matches(at, true), Ok(true))
                };
                if !original(&stage.path) || !matches!(resolve_target(path), Ok(p) if p == target) {
                    stage.protect(&dir)?;
                    if !draft(&target, &stage.file)
                        || replace::exchange(&stage.path, &target) != replace::Exchange::Swapped
                        || !draft(&stage.path, &stage.file)
                    {
                        return Err(stage.conflict());
                    }
                    stage.ours = true;
                    continue;
                }
                // A writer can still be appending through a handle opened before the swap.
                #[cfg(test)]
                crate::store::drill::point("config-before-discard").unwrap();
                if !same_file(&dir, parent(&target)).unwrap_or(false)
                    || !draft(&target, &stage.file)
                    || !original(&stage.path)
                {
                    stage.protect(&dir)?;
                    return Err(stage.conflict());
                }
                fs::remove_file(&stage.path).map_err(|_| stage.conflict())?;
            }
        } else {
            match fsio::retry_windows(|| {
                if !current().map_err(|_| io::ErrorKind::InvalidData)? {
                    return Ok(false);
                }
                fsio::rename_to_missing(&stage.path, &target).map(|()| true)
            }) {
                Ok(true) => stage.ours = false,
                Ok(false) => continue,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        if !same_file(&dir, parent(&target)).unwrap_or(false)
            || !matches!(resolve_target(path),Ok(p) if p==target)
        {
            return Err(Error::Unconfirmed);
        }
        confirm(&dir)?;
        return Ok(output);
    }
    Err(Error::Changed)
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
    use std::sync::Arc;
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
        let result = update_file(&path, |current| {
            attempts += 1;
            let prefix = current
                .map(|b| std::str::from_utf8(b).unwrap())
                .unwrap_or("");
            Ok(Edit::Write {
                bytes: format!("{prefix}ours = true\n").into_bytes(),
                output: (),
            })
        });
        assert_eq!(attempts, 2);
        result.unwrap();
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
        assert!(matches!(err, Error::Changed), "{err:?}");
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
        assert!(matches!(read_file(&folder), Err(Error::Unsafe)));
        assert!(matches!(
            update_file(&folder, |_| Ok(Edit::Write {
                bytes: b"x".to_vec(),
                output: (),
            })),
            Err(Error::Unsafe)
        ));

        let ro = dir.path().join("readonly.toml");
        fs::write(&ro, "keep = 1\n").unwrap();
        let original = fs::metadata(&ro).unwrap().permissions();
        let mut perms = original.clone();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();

        let result = update_file(&ro, |_| {
            Ok(Edit::Write {
                bytes: b"changed = 2\n".to_vec(),
                output: (),
            })
        });
        assert!(matches!(result, Err(Error::ReadOnly)));
        assert_eq!(fs::read_to_string(&ro).unwrap(), "keep = 1\n");

        // Keep returns Ok without failing on a read-only file.
        let kept = update_file(&ro, |_| Ok(Edit::Keep("unchanged"))).unwrap();
        assert_eq!(kept, "unchanged");

        fs::set_permissions(&ro, original).unwrap();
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
        assert!(matches!(read_file(&loop_a), Err(Error::Unsafe)));
        assert!(matches!(
            update_file(&loop_a, |_| Ok(Edit::Write {
                bytes: b"x".to_vec(),
                output: (),
            })),
            Err(Error::Unsafe)
        ));
    }
    #[cfg(unix)]
    #[test]
    fn repair_refuses_hard_links_owner_read_only_and_non_file_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let alias = dir.path().join("alias");
        fs::write(&path, "old").unwrap();
        fs::hard_link(&path, &alias).unwrap();
        let write = || {
            update_file(&path, |_| {
                Ok(Edit::Write {
                    bytes: b"new".to_vec(),
                    output: (),
                })
            })
        };
        assert_eq!(write(), Err(Error::Linked));
        fs::remove_file(&alias).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o460)).unwrap();
        assert_eq!(write(), Err(Error::ReadOnly));
        assert_eq!(fs::read(&path).unwrap(), b"old");
        fs::remove_file(&path).unwrap();
        symlink("absent/..", &path).unwrap();
        assert!(write().is_err());
        assert!(!dir.path().join("absent").exists());
    }

    #[cfg(unix)]
    #[test]
    fn repair_keeps_the_edit_that_arrives_between_compare_and_exchange() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "old").unwrap();
        let editor = path.clone();
        let mut first = true;
        crate::store::drill::testing::on("s4-swap", move || {
            if std::mem::take(&mut first) {
                fs::write(&editor, "editor")?;
            }
            Ok(())
        });
        update_file(&path, |bytes| {
            Ok(Edit::Write {
                bytes: [bytes.unwrap(), b"+ours"].concat(),
                output: (),
            })
        })
        .unwrap();
        crate::store::drill::testing::clear();
        assert_eq!(fs::read(&path).unwrap(), b"editor+ours");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn repair_distinguishes_failed_directory_sync_from_unsupported_sync() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for code in [libc::EIO, libc::ENOTSUP] {
            crate::store::drill::testing::on("config-directory-sync", move || {
                Err(io::Error::from_raw_os_error(code))
            });
            let result = update_file(&path, |_| {
                Ok(Edit::Write {
                    bytes: b"written".to_vec(),
                    output: (),
                })
            });
            crate::store::drill::testing::clear();
            assert_eq!(
                result,
                if code == libc::EIO {
                    Err(Error::Unconfirmed)
                } else {
                    Ok(())
                }
            );
            assert_eq!(fs::read(&path).unwrap(), b"written");
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn repair_preserves_tags_and_acl_and_refuses_finder_lock() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "original").unwrap();
        let run = |cmd: &str, args: &[&str]| {
            let out = Command::new(cmd).args(args).arg(&path).output().unwrap();
            assert!(
                out.status.success(),
                "{cmd} {:?}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let name = "com.apple.metadata:kMDItemFinderComment";
        run("xattr", &["-w", name, "keep me"]);
        let expected = run("xattr", &["-p", name]);
        run("chmod", &["+a", "everyone deny execute"]);
        let write = || {
            update_file(&path, |_| {
                Ok(Edit::Write {
                    bytes: b"new".to_vec(),
                    output: (),
                })
            })
        };
        write().unwrap();
        assert_eq!(run("xattr", &["-p", name]), expected);
        assert!(String::from_utf8_lossy(&run("ls", &["-le"])).contains("deny execute"));
        run("chflags", &["uchg"]);
        let refused = write();
        run("chflags", &["nouchg"]);
        assert!(refused.is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn repair_reclaims_only_its_own_interrupted_stage() {
        use std::process::Command;
        if let Some(path) = std::env::var_os("EVB_TEST_STAGE_EXIT") {
            let _guard = test_hooks::on_before_replace(|_| std::process::exit(73));
            update_file(Path::new(&path), |_| {
                Ok(Edit::Write {
                    bytes: b"private".to_vec(),
                    output: (),
                })
            })
            .unwrap();
            panic!("the interruption did not run");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "original").unwrap();
        let foreign = dir.path().join(".evb-mcp-1-2.stage");
        fs::write(&foreign, "keep").unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .arg("repair_reclaims_only_its_own_interrupted_stage")
            .env("EVB_TEST_STAGE_EXIT", &path)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        assert_eq!(fs::read(&path).unwrap(), b"original");
        update_file(&path, |_| Ok(Edit::Keep(()))).unwrap();
        assert_eq!(fs::read(&foreign).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn repair_refuses_a_file_above_the_limit_and_keeps_its_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert!(read_file(&path).is_err());
        assert!(
            update_file(&path, |_| Ok(Edit::Write {
                bytes: vec![],
                output: ()
            }))
            .is_err()
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_BYTES + 1);
    }
    #[cfg(unix)]
    #[test]
    fn repair_parent_move_restarts_without_leaving_a_token_in_the_old_directory() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let moved = root.path().join("moved");
        fs::create_dir(&home).unwrap();
        let target = home.join("config.toml");
        fs::write(&target, "first").unwrap();
        let away = moved.clone();
        let _guard = test_hooks::on_before_replace(move |target| {
            if !away.exists() {
                let parent = target.parent().unwrap();
                fs::rename(parent, &away).unwrap();
                fs::create_dir(parent).unwrap();
                fs::write(target, "second").unwrap();
            }
        });
        update_file(&target, |data| {
            Ok(Edit::Write {
                bytes: [data.unwrap(), b"+private"].concat(),
                output: (),
            })
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second+private");
        assert_eq!(fs::read(moved.join("config.toml")).unwrap(), b"first");
        assert_eq!(fs::read_dir(&moved).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_the_second_save_even_after_the_next_update() {
        use std::os::unix::fs::PermissionsExt;
        for rights_only in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            fs::write(&path, "A").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let editor = path.clone();
            let mut swap = 0;
            crate::store::drill::testing::on("s4-swap", move || {
                swap += 1;
                match swap {
                    1 => fs::write(&editor, "B"),
                    2 if rights_only => {
                        fs::set_permissions(&editor, fs::Permissions::from_mode(0o640))
                    }
                    2 => fs::write(&editor, "C"),
                    _ => panic!("retried an unresolved conflict"),
                }
            });
            let result = update_file(&path, |_| {
                Ok(Edit::Write {
                    bytes: b"D".to_vec(),
                    output: (),
                })
            });
            crate::store::drill::testing::clear();
            let Err(Error::Conflict(name)) = result else {
                panic!("{result:?}")
            };
            update_file(&path, |_| Ok(Edit::Keep(()))).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"B");
            let recovery = dir.path().join(name);
            if rights_only {
                assert_eq!(
                    fs::metadata(&recovery).unwrap().permissions().mode() & 0o777,
                    0o640
                );
            }
            assert_eq!(
                fs::read(recovery).unwrap(),
                if rights_only { b"D" } else { b"C" }
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn append_to_open_original_survives_disposal_and_the_next_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "old").unwrap();
        let mut editor = OpenOptions::new().append(true).open(&path).unwrap();
        crate::store::drill::testing::on("config-before-discard", move || {
            editor.write_all(b"+editor")?;
            editor.sync_all()
        });
        let result = update_file(&path, |_| {
            Ok(Edit::Write {
                bytes: b"old+ours".to_vec(),
                output: (),
            })
        });
        crate::store::drill::testing::clear();
        let Err(Error::Conflict(name)) = result else {
            panic!("{result:?}")
        };
        update_file(&path, |_| Ok(Edit::Keep(()))).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old+ours");
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"old+editor");
    }

    #[cfg(windows)]
    #[test]
    fn windows_replacement_preserves_the_named_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "original").unwrap();
        let stream = dir.path().join("config.toml:notes");
        fs::write(&stream, "keep").unwrap();
        let result = update_file(&path, |_| {
            Ok(Edit::Write {
                bytes: b"new".to_vec(),
                output: (),
            })
        });
        result.unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new");
        assert_eq!(fs::read(stream).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
