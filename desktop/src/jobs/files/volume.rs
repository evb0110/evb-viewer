//! Whether a file is on a disk of this computer. The question itself never waits for a drive: it reads the
//! system's list of volumes, and looks only at names on those that are known to be local.
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Whether `path` is known to be on a local disk. Not for a network drive, a cloud folder or anything unknown.
pub(crate) fn is_local(path: &Path) -> bool {
    let volumes = Volumes::read();
    leads_to_local(path, &|there| volumes.has_local(there))
}

/// Follows the links in `path` as long as each name before them is on a volume that `is_local` knows.
fn leads_to_local(path: &Path, is_local: &dyn Fn(&Path) -> bool) -> bool {
    const LINKS: usize = 16;
    if !path.is_absolute() {
        return false;
    }
    let mut whole = path.to_owned();
    for _ in 0..LINKS {
        let mut there = PathBuf::new();
        let mut parts = whole.components();
        let link = loop {
            match parts.next() {
                None => return is_local(&there),
                Some(Component::ParentDir) => {
                    there.pop();
                    continue;
                }
                Some(part) => there.push(part),
            }
            if !there.has_root() || there.parent().is_none() {
                continue;
            }
            if !is_local(&there) {
                return false;
            }
            match fs::symlink_metadata(&there) {
                Ok(meta) if leads_away(&meta) => break fs::read_link(&there),
                Ok(_) => {}
                Err(error) => return error.kind() == io::ErrorKind::NotFound,
            }
        };
        // Where a junction or a cloud folder of Windows leads is not looked at.
        let Some(target) = link.ok().filter(|_| cfg!(not(windows))) else {
            return false;
        };
        there.pop();
        whole = there.join(target).join(parts.as_path());
    }
    false
}

#[cfg(windows)]
fn leads_away(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
}

#[cfg(not(windows))]
fn leads_away(meta: &fs::Metadata) -> bool {
    meta.is_symlink()
}

#[cfg(windows)]
struct Volumes;

#[cfg(windows)]
impl Volumes {
    fn read() -> Self {
        Self
    }

    fn has_local(&self, path: &Path) -> bool {
        use std::path::Prefix;
        const DRIVE_FIXED: u32 = 3;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return false;
        };
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `root` is a string that ends in zero.
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
        kind == DRIVE_FIXED
    }
}

/// Each mount point, and whether its volume is a known local disk. A later one covers an earlier.
#[cfg(not(windows))]
struct Volumes(Vec<(PathBuf, bool)>);

#[cfg(not(windows))]
impl Volumes {
    fn has_local(&self, path: &Path) -> bool {
        // The files of a cloud service, on the disk but fetched by a program.
        let is_cloud = |part: Component| {
            let part = part.as_os_str();
            cfg!(target_os = "macos") && (part == "CloudStorage" || part == "Mobile Documents")
        };
        if path.components().any(is_cloud) {
            return false;
        }
        let around = self.0.iter().filter(|(mount, _)| path.starts_with(mount));
        around
            .max_by_key(|(mount, _)| mount.components().count())
            .is_some_and(|(_, is_local)| *is_local)
    }
}

#[cfg(target_os = "macos")]
impl Volumes {
    fn read() -> Self {
        use std::os::unix::ffi::OsStrExt as _;
        // SAFETY: without a buffer the call only counts.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let room = usize::try_from(count).unwrap_or(0) + 8;
        // SAFETY: all-zero values of this plain C struct are valid.
        let mut found: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; room];
        let bytes = i32::try_from(std::mem::size_of_val(found.as_slice())).unwrap_or(0);
        // SAFETY: the buffer has `bytes` bytes. MNT_NOWAIT gives what is known and asks no drive.
        let count = unsafe { libc::getfsstat(found.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        found.truncate(usize::try_from(count).unwrap_or(0));
        let volumes = found.iter().map(|volume| {
            let name: Vec<u8> = (volume.f_mntonname.iter())
                .take_while(|byte| **byte != 0)
                .map(|byte| byte.to_ne_bytes()[0])
                .collect();
            let is_local = volume.f_flags & libc::MNT_LOCAL.cast_unsigned() != 0;
            (std::ffi::OsStr::from_bytes(&name).into(), is_local)
        });
        Self(volumes.collect())
    }
}

#[cfg(target_os = "linux")]
impl Volumes {
    fn read() -> Self {
        Self::parse(&fs::read("/proc/self/mountinfo").unwrap_or_default())
    }

    /// <https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html>
    fn parse(mounts: &[u8]) -> Self {
        const LOCAL: [&[u8]; 13] = [
            b"ext2",
            b"ext3",
            b"ext4",
            b"btrfs",
            b"xfs",
            b"zfs",
            b"f2fs",
            b"bcachefs",
            b"tmpfs",
            b"overlay",
            b"vfat",
            b"exfat",
            b"ntfs3",
        ];
        let volumes = mounts.split(|byte| *byte == b'\n').filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ');
            let mount = fields.nth(4)?;
            let kind = fields.skip_while(|field| *field != b"-").nth(1)?;
            Some((unescaped(mount), LOCAL.contains(&kind)))
        });
        Self(volumes.collect())
    }
}

/// A name in which the system writes a space, a tab, a line end and a backslash as `\` and three digits.
#[cfg(target_os = "linux")]
fn unescaped(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    let mut plain = Vec::with_capacity(name.len());
    let mut rest = name;
    while let Some((&byte, after)) = rest.split_first() {
        let digits = after.get(..3).filter(|_| byte == b'\\');
        let code = digits
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        plain.push(code.unwrap_or(byte));
        rest = if code.is_some() { &after[3..] } else { after };
    }
    std::ffi::OsString::from_vec(plain).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_this_computer_is_local() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_local(&dir.path().join("a.pdf")));
        assert!(!is_local(Path::new("a.pdf")));
        if cfg!(windows) {
            assert!(!is_local(Path::new(r"\\server\share\a.pdf")));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn network_drives_and_unknown_volumes_are_not_local() {
        let volumes = Volumes::parse(
            b"21 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
              40 21 0:50 / /mnt/far rw - nfs4 server:/ rw\n\
              41 21 0:51 / /mnt/my\\040share rw shared:7 master:2 - cifs //server/share rw\n\
              42 21 0:52 / /mnt/cloud rw - fuse.rclone cloud: rw\n\
              43 21 0:53 / /mnt/new rw - brandnewfs none rw\n",
        );
        for (path, is_local) in [
            ("/files/a.pdf", true),
            ("/mnt/a.pdf", true),
            ("/mnt/farther/a.pdf", true),
            ("/mnt/far", false),
            ("/mnt/far/1/a.pdf", false),
            ("/mnt/my share/a.pdf", false),
            ("/mnt/cloud/a.pdf", false),
            ("/mnt/new/a.pdf", false),
        ] {
            assert_eq!(volumes.has_local(Path::new(path)), is_local, "{path}");
        }
        assert!(!Volumes(Vec::new()).has_local(Path::new("/files/a.pdf")));
    }

    /// Nothing on the far drive is looked at, also not behind a link.
    #[cfg(unix)]
    #[test]
    fn a_link_is_as_local_as_the_place_it_leads_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let far = root.join("far");
        for name in ["near", "far"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        for (target, link) in [
            ("far", "to-far"),
            ("near/../near", "to-near"),
            ("loop", "loop"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }
        for (path, expected) in [
            ("near/a.pdf", true),
            ("to-near/a.pdf", true),
            ("far/a.pdf", false),
            ("to-far/a.pdf", false),
            ("loop/a.pdf", false),
        ] {
            let found = leads_to_local(&root.join(path), &|there| !there.starts_with(&far));
            assert_eq!(found, expected, "{path}");
        }
    }
}
