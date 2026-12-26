use std::{collections::BTreeMap, io, path::Path, sync::Mutex};

/// A private copy of a PDF on a disk that cannot share its bytes must leave this much free, and a tenth
/// of the volume.
const LEAST_FREE: u64 = 2 << 30;

/// One process owns a store. Count only bytes its copy workers have yet to
/// flush, grouped by the documents folder shared by their private directories.
static COPYING: Mutex<BTreeMap<std::path::PathBuf, u64>> = Mutex::new(BTreeMap::new());

pub struct CopySpace<'a> {
    documents: &'a Path,
    left: u64,
}

impl<'a> CopySpace<'a> {
    pub fn reserve(folder: &'a Path, length: u64, room: fn(&Path, u64) -> bool) -> Option<Self> {
        let documents = folder.parent().unwrap_or(folder);
        let mut copying = COPYING.lock().unwrap();
        let total = copying
            .get(documents)
            .copied()
            .unwrap_or_default()
            .checked_add(length)?;
        if !room(folder, total) {
            return None;
        }
        if length != 0 {
            copying.insert(documents.to_owned(), total);
        }
        Some(Self {
            documents,
            left: length,
        })
    }

    /// Flushed bytes now count against free space. Recheck the rest against
    /// what other applications may have taken in the meantime.
    pub fn flushed(&mut self, bytes: u64, folder: &Path, room: fn(&Path, u64) -> bool) -> bool {
        let total = self.release(bytes);
        self.left == 0 || room(folder, total)
    }

    fn release(&mut self, bytes: u64) -> u64 {
        self.left -= bytes;
        let mut copying = COPYING.lock().unwrap();
        let pending = copying.get_mut(self.documents).expect("reserved copy");
        *pending -= bytes;
        let total = *pending;
        if total == 0 {
            copying.remove(self.documents);
        }
        total
    }
}

impl Drop for CopySpace<'_> {
    fn drop(&mut self) {
        if self.left > 0 {
            self.release(self.left);
        }
    }
}

/// Whether the volume at `path` has room for a convenience copy of `length` bytes.
pub fn leaves_room(path: &Path, length: u64) -> bool {
    #[cfg(test)]
    if let Some(room) = ROOM.get() {
        return room;
    }
    on_volume(path).is_ok_and(|space| space.leaves(length))
}

#[cfg(test)]
thread_local! {
    /// Lets a test say whether the volume has room, whatever this machine's has.
    pub static ROOM: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// What a volume has, in bytes: free for this user, and in all.
#[derive(Clone, Copy)]
struct Space {
    free: u64,
    total: u64,
}

impl Space {
    fn leaves(self, length: u64) -> bool {
        self.free
            .checked_sub(length)
            .is_some_and(|left| left >= LEAST_FREE.max(self.total / 10))
    }
}

/// A new namespace has no directory yet. Query its nearest existing ancestor
/// so the free-space check runs on the right volume without creating anything.
pub(in crate::store) fn available(path: &Path) -> io::Result<u64> {
    available_with(path, on_volume)
}

fn available_with(path: &Path, volume: impl FnOnce(&Path) -> io::Result<Space>) -> io::Result<u64> {
    for candidate in path.ancestors() {
        if candidate.try_exists()? {
            return volume(candidate).map(|space| space.free);
        }
    }
    Err(io::Error::other("cannot identify the profile volume"))
}

#[cfg(unix)]
fn on_volume(path: &Path) -> io::Result<Space> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut info = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the name is NUL-terminated and the writable output is a
    // statvfs. POSIX initializes it only on success.
    if unsafe { libc::statvfs(name.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded.
    let info = unsafe { info.assume_init() };
    #[allow(
        clippy::unnecessary_cast,
        reason = "the two libc field widths vary by target"
    )]
    let bytes = |blocks: u64| blocks.saturating_mul(info.f_frsize as u64);
    #[allow(
        clippy::unnecessary_cast,
        reason = "the libc field width varies by target"
    )]
    Ok(Space {
        free: bytes(info.f_bavail as u64),
        total: bytes(info.f_blocks as u64),
    })
}

#[cfg(windows)]
fn on_volume(path: &Path) -> io::Result<Space> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, mut total) = (0, 0);
    // SAFETY: wide is NUL-terminated and both requested outputs are u64s.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Space { free, total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_convenience_copy_leaves_two_gigabytes_and_a_tenth_of_the_disk() {
        const GIB: u64 = 1 << 30;
        let small = |free| Space {
            free,
            total: 10 * GIB,
        };
        assert!(small(3 * GIB).leaves(GIB));
        assert!(!small(3 * GIB).leaves(GIB + 1));
        assert!(!small(GIB).leaves(3 * GIB));
        let large = |free| Space {
            free,
            total: 1000 * GIB,
        };
        assert!(large(101 * GIB).leaves(GIB));
        assert!(!large(100 * GIB).leaves(1));
        assert!(on_volume(Path::new(".")).unwrap().total > 0);
    }

    #[test]
    fn available_reports_space_for_existing_and_uncreated_paths() {
        let dir = tempfile::tempdir().unwrap();
        let uncreated = dir.path().join("future-namespace").join("nested");
        assert!(!uncreated.exists());

        let before = on_volume(dir.path()).expect("existing directory must resolve its volume");
        let existing = available(dir.path()).expect("existing directory must resolve its volume");
        let missing =
            available(&uncreated).expect("uncreated path must resolve its nearest ancestor");
        let after = on_volume(dir.path()).expect("existing directory must resolve its volume");

        let max_total = before.total.max(after.total);
        assert!(max_total > 0);
        let low = before.free.min(after.free);
        let high = before.free.max(after.free);
        // Allow normal concurrent disk fluctuation on the same volume, while keeping the lower
        // bound strictly above zero whenever the volume actually has free space and below total.
        let slack = (max_total / 10)
            .min(low / 2)
            .min(4 << 30)
            .saturating_add(high.saturating_sub(low));
        for (label, value) in [("existing", existing), ("uncreated", missing)] {
            assert!(
                value <= max_total,
                "{label} available ({value}) exceeded volume total ({max_total})"
            );
            assert!(
                value >= low.saturating_sub(slack) && value <= high.saturating_add(slack),
                "{label} available ({value}) drifted outside ancestor volume range [{low}..={high}] (slack {slack})"
            );
        }
    }

    #[test]
    fn available_with_queries_nearest_existing_ancestor_and_forwards_zero_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let uncreated = dir.path().join("future-namespace").join("nested");
        assert!(!uncreated.exists());

        let mut queried = None;
        let reported = available_with(&uncreated, |candidate| {
            queried = Some(candidate.to_path_buf());
            Ok(Space {
                free: 123_456,
                total: 1_000_000,
            })
        })
        .unwrap();
        assert_eq!(queried.as_deref(), Some(dir.path()));
        assert_eq!(reported, 123_456);

        let zero = available_with(&uncreated, |_| {
            Ok(Space {
                free: 0,
                total: 4096,
            })
        })
        .unwrap();
        assert_eq!(zero, 0);

        let error = available_with(&uncreated, |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
}
