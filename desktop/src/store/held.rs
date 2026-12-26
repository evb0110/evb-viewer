//! Files of the user that stay open with their document. A FUSE drive (sshfs, rclone and most cloud folders of
//! Linux) is asked each time a handle closes, also when a process the app starts closes its copies. Once such a
//! drive stays silent, no engine would start any more, not even for a document on another disk, and the window
//! would wait when it lets a document go. So a file there is held by its identity alone, which closes without
//! a question, and opened again when its bytes are needed.
use std::{
    fs::File,
    io,
    ops::{Deref, DerefMut},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// The same file, as the document holds it. Asks the drive: only for a worker.
pub fn held(file: File) -> File {
    #[cfg(target_os = "linux")]
    if is_asked_at_close(&file)
        && let Ok(held) = by_identity(&file)
    {
        return held;
    }
    file
}

#[cfg(target_os = "linux")]
fn is_asked_at_close(file: &File) -> bool {
    use std::os::fd::AsRawFd as _;
    // SAFETY: an all-zero statfs is a valid value of this plain C struct.
    let mut info: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor is open and the buffer has the type the call fills.
    let failed = unsafe { libc::fstatfs(file.as_raw_fd(), &raw mut info) } != 0;
    failed || info.f_type == libc::FUSE_SUPER_MAGIC
}

#[cfg(target_os = "linux")]
fn by_identity(file: &File) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(place(file))
}

/// Leads to this very file, whatever its name has become.
#[cfg(target_os = "linux")]
fn place(file: &File) -> String {
    use std::os::fd::AsRawFd as _;
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

/// A held file whose bytes somebody reads later.
pub struct Held(Mutex<File>);

/// Its bytes. Each reader has the file cursor for itself.
pub struct Bytes<'a> {
    held: MutexGuard<'a, File>,
    again: Option<File>,
}

impl Held {
    pub fn new(file: File) -> Self {
        Self(Mutex::new(held(file)))
    }

    /// Wraps a handle that already passed through `held()` (such as a cloned
    /// `Grant` descriptor) without touching the drive again.
    pub fn from_held(file: File) -> Self {
        Self(Mutex::new(file))
    }

    /// For its metadata.
    pub fn file(&self) -> MutexGuard<'_, File> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn bytes(&self) -> io::Result<Bytes<'_>> {
        let held = self.file();
        #[cfg(target_os = "linux")]
        let again = {
            use std::os::fd::AsRawFd as _;
            // SAFETY: the descriptor is open.
            let flags = unsafe { libc::fcntl(held.as_raw_fd(), libc::F_GETFL) };
            let is_identity = flags & libc::O_PATH != 0;
            is_identity.then(|| File::open(place(&held))).transpose()?
        };
        #[cfg(not(target_os = "linux"))]
        let again = None;
        Ok(Bytes { held, again })
    }
}

impl Deref for Bytes<'_> {
    type Target = File;

    fn deref(&self) -> &File {
        self.again.as_ref().unwrap_or(&self.held)
    }
}

impl DerefMut for Bytes<'_> {
    fn deref_mut(&mut self) -> &mut File {
        self.again.as_mut().unwrap_or(&mut self.held)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Read as _;

    #[test]
    fn a_file_held_by_identity_is_still_that_file_and_gives_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"first").unwrap();
        let file = File::open(&path).unwrap();
        assert!(!is_asked_at_close(&file));
        let held = Held(Mutex::new(by_identity(&file).unwrap()));
        drop(file);
        std::fs::rename(&path, dir.path().join("b.pdf")).unwrap();
        std::fs::write(&path, b"other file").unwrap();
        assert_eq!(held.file().metadata().unwrap().len(), 5);
        for _ in 0..2 {
            let mut text = String::new();
            held.bytes().unwrap().read_to_string(&mut text).unwrap();
            assert_eq!(text, "first");
        }
    }
}
