//! `--exchange-paths STAGED DESTINATION`: swaps two regular files in one
//! directory in a single atomic step, so a checked desktop Save never leaves
//! the saved path missing (#353). It prints `{"status":"exchanged"}` or
//! `{"status":"unsupported","reason":"..."}` on stdout; any other failure
//! returns an `io::Error` with nothing moved. It is not a general rename.

use std::{fs, io, path::Path};

pub(crate) fn run_exchange_paths(staged: &Path, destination: &Path) -> io::Result<()> {
    check_sibling_files(staged, destination)?;
    match exchange(staged, destination)? {
        None => println!(r#"{{"status":"exchanged"}}"#),
        Some(reason) => println!(r#"{{"status":"unsupported","reason":"{reason}"}}"#),
    }
    Ok(())
}

/// Both names must be existing regular files, not links, in one directory.
fn check_sibling_files(staged: &Path, destination: &Path) -> io::Result<()> {
    for path in [staged, destination] {
        if !fs::symlink_metadata(path)?.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("exchange-paths needs a regular file: {}", path.display()),
            ));
        }
    }
    let folder = |path: &Path| match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => fs::canonicalize(parent),
        _ => fs::canonicalize("."),
    };
    if staged.file_name() == destination.file_name() || folder(staged)? != folder(destination)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "exchange-paths needs two different files in one directory",
        ));
    }
    Ok(())
}

/// `None` once exchanged; the reason when this volume or platform has no exchange, with nothing moved.
#[cfg(target_os = "macos")]
fn exchange(staged: &Path, destination: &Path) -> io::Result<Option<&'static str>> {
    let (from, to) = (c_path(staged)?, c_path(destination)?);
    // FAT volumes accept RENAME_SWAP and perform a plain rename over the
    // destination, so only an affirmative volume capability is trusted.
    #[repr(C)]
    struct VolumeCapabilities {
        length: u32,
        capabilities: libc::vol_capabilities_attr_t,
    }
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut answer = std::mem::MaybeUninit::<VolumeCapabilities>::zeroed();
    // SAFETY: both pointers name live buffers of the sizes passed.
    let status = unsafe {
        libc::getattrlist(
            to.as_ptr(),
            (&raw mut request).cast(),
            answer.as_mut_ptr().cast(),
            std::mem::size_of::<VolumeCapabilities>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zero-initialized plain integers, filled by a successful call.
    let interfaces = unsafe { answer.assume_init() }.capabilities;
    let index = libc::VOL_CAPABILITIES_INTERFACES;
    let swap = libc::VOL_CAP_INT_RENAME_SWAP;
    if interfaces.valid[index] & swap == 0 || interfaces.capabilities[index] & swap == 0 {
        return Ok(Some("volume-has-no-rename-swap"));
    }
    // SAFETY: both arguments are NUL-terminated paths that outlive the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn exchange(staged: &Path, destination: &Path) -> io::Result<Option<&'static str>> {
    const EXFAT_SUPER_MAGIC: u64 = 0x2011_BAB0;
    let (from, to) = (c_path(staged)?, c_path(destination)?);
    // FAT-family volumes number inodes in memory, so the staged file's
    // witness would not survive a restart; they keep the present sequence.
    let mut volume = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: a NUL-terminated path and a buffer of the type statfs fills.
    if unsafe { libc::statfs(to.as_ptr(), volume.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zero-initialized plain integers, filled by a successful call.
    let kind = unsafe { volume.assume_init() }.f_type as u64;
    if kind == libc::MSDOS_SUPER_MAGIC as u64 || kind == EXFAT_SUPER_MAGIC {
        return Ok(Some("fat-volume"));
    }
    // The raw system call does not depend on the glibc version shipping renameat2.
    // SAFETY: two NUL-terminated paths that outlive the call, relative to the working directory.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if status == 0 {
        return Ok(None);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            Ok(Some("filesystem-has-no-rename-exchange"))
        }
        _ => Err(error),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn exchange(_staged: &Path, _destination: &Path) -> io::Result<Option<&'static str>> {
    Ok(Some("platform-has-no-exchange"))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
use tests::exchange_syscalls as libc;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn folder(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "evb-exchange-paths-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn exchanges_two_files_whole() {
        let dir = folder("swap");
        let (staged, destination) = (dir.join(".0123456789abcdef.tmp"), dir.join("a.pdf"));
        fs::write(&staged, b"new bytes").unwrap();
        fs::write(&destination, b"old").unwrap();
        let identity = |path: &Path| {
            let metadata = fs::symlink_metadata(path).unwrap();
            #[cfg(unix)]
            return std::os::unix::fs::MetadataExt::ino(&metadata);
            #[cfg(not(unix))]
            return metadata.len();
        };
        let (staged_id, destination_id) = (identity(&staged), identity(&destination));
        check_sibling_files(&staged, &destination).unwrap();
        let outcome = exchange(&staged, &destination).unwrap();
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert_eq!(outcome, None, "the temp folder's volume should exchange");
            assert_eq!(fs::read(&destination).unwrap(), b"new bytes");
            assert_eq!(fs::read(&staged).unwrap(), b"old");
            assert_eq!(identity(&destination), staged_id);
            assert_eq!(identity(&staged), destination_id);
        } else {
            assert!(outcome.is_some());
            assert_eq!(fs::read(&destination).unwrap(), b"old");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_anything_but_two_sibling_files_and_moves_nothing() {
        let dir = folder("refuse");
        let other = folder("refuse-other");
        let staged = dir.join(".0123456789abcdef.tmp");
        fs::write(&staged, b"new").unwrap();
        fs::write(other.join("a.pdf"), b"old").unwrap();
        for (destination, expected) in [
            (dir.join("missing.pdf"), io::ErrorKind::NotFound),
            (other.join("a.pdf"), io::ErrorKind::InvalidInput),
            (dir.clone(), io::ErrorKind::InvalidInput),
            (staged.clone(), io::ErrorKind::InvalidInput),
        ] {
            assert_eq!(
                run_exchange_paths(&staged, &destination)
                    .unwrap_err()
                    .kind(),
                expected
            );
        }
        assert_eq!(fs::read(&staged).unwrap(), b"new");
        assert!(!dir.join("missing.pdf").exists());
        assert_eq!(fs::read(other.join("a.pdf")).unwrap(), b"old");
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_at_either_endpoint() {
        use std::os::unix::fs::symlink;

        let dir = folder("symlink");
        let (file, target, link) = (dir.join("a.pdf"), dir.join("target"), dir.join("link"));
        fs::write(&file, b"pdf").unwrap();
        fs::write(&target, b"target").unwrap();
        symlink(&target, &link).unwrap();

        for (staged, destination) in [(&link, &file), (&file, &link)] {
            assert_eq!(
                run_exchange_paths(staged, destination).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(fs::read_link(&link).unwrap(), target);
            assert_eq!(fs::read(&target).unwrap(), b"target");
            assert_eq!(fs::read(&file).unwrap(), b"pdf");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn exchanges_bare_sibling_names() {
        let dir = folder("bare-siblings");
        fs::write(dir.join("staged.tmp"), b"new").unwrap();
        fs::write(dir.join("a.pdf"), b"old").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "exchange_paths::tests::exchange_fixture",
                "--nocapture",
            ])
            .env("EVB_TEST_EXCHANGE_FIXTURE", "1")
            .current_dir(&dir)
            .output()
            .unwrap();
        let contents = (
            fs::read(dir.join("staged.tmp")),
            fs::read(dir.join("a.pdf")),
        );
        fs::remove_dir_all(dir).unwrap();

        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).ends_with("{\"status\":\"exchanged\"}\n"));
        assert_eq!(contents.0.unwrap(), b"old");
        assert_eq!(contents.1.unwrap(), b"new");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    #[ignore = "subprocess entry point for exchanges_bare_sibling_names"]
    fn exchange_fixture() {
        if std::env::var_os("EVB_TEST_EXCHANGE_FIXTURE").is_some() {
            run_exchange_paths(Path::new("staged.tmp"), Path::new("a.pdf")).unwrap();
            std::process::exit(0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn requires_both_valid_and_supported_rename_swap_bits() {
        let swap = ::libc::VOL_CAP_INT_RENAME_SWAP;
        let other = ::libc::VOL_CAP_INT_ATTRLIST;
        for (valid, supported) in [(other, swap | other), (swap | other, other), (0, 0)] {
            let (result, renames) = exchange_syscalls::probe((valid, supported), 0);
            assert_eq!(result.unwrap(), Some("volume-has-no-rename-swap"));
            assert_eq!(renames, 0);
        }
        let (result, renames) = exchange_syscalls::probe((swap | other, swap | other), 0);
        assert_eq!(result.unwrap(), None);
        assert_eq!(renames, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn preserves_macos_volume_probe_and_rename_errors() {
        let swap = ::libc::VOL_CAP_INT_RENAME_SWAP;
        for errno in [
            ::libc::ENOTSUP,
            ::libc::EINVAL,
            ::libc::EXDEV,
            ::libc::EACCES,
        ] {
            let (result, renames) = exchange_syscalls::probe((swap, swap), errno);
            assert_eq!(result.unwrap_err().raw_os_error(), Some(errno));
            assert_eq!(renames, 1);
        }
        let dir = folder("missing-volume");
        let missing = dir.join("missing");
        let result = exchange(&dir.join("staged"), &missing);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.unwrap_err().raw_os_error(), Some(::libc::ENOENT));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_fat_and_exfat_without_attempting_rename() {
        for magic in [0x4d44, 0x2011_bab0] {
            let (result, renames) = exchange_syscalls::probe(magic, 0);
            assert_eq!(result.unwrap(), Some("fat-volume"), "magic {magic:#x}");
            assert_eq!(renames, 0);
        }
        let (result, renames) = exchange_syscalls::probe(0xef53, 0);
        assert_eq!(result.unwrap(), None);
        assert_eq!(renames, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reports_only_unsupported_linux_rename_errors_as_unsupported() {
        for errno in [::libc::EINVAL, ::libc::ENOSYS, ::libc::EOPNOTSUPP] {
            let (result, renames) = exchange_syscalls::probe(0xef53, errno);
            assert_eq!(result.unwrap(), Some("filesystem-has-no-rename-exchange"));
            assert_eq!(renames, 1);
        }
        for errno in [::libc::EACCES, ::libc::ENOENT, ::libc::EXDEV] {
            let (result, renames) = exchange_syscalls::probe(0xef53, errno);
            assert_eq!(result.unwrap_err().raw_os_error(), Some(errno));
            assert_eq!(renames, 1);
        }
    }

    // Substitute only the OS boundary in the unit-test binary. Threads without
    // a probe still make the real syscalls, including the inode-swap tests.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) mod exchange_syscalls {
        pub(in crate::exchange_paths) use ::libc::*;
        use std::cell::Cell;

        #[cfg(target_os = "macos")]
        type Volume = (u32, u32);
        #[cfg(target_os = "linux")]
        type Volume = u32;

        struct Probe {
            volume: Volume,
            rename_errno: c_int,
            renames: usize,
        }

        thread_local! {
            static PROBE: Cell<Option<Probe>> = const { Cell::new(None) };
        }

        pub(super) fn probe(
            volume: Volume,
            rename_errno: c_int,
        ) -> (std::io::Result<Option<&'static str>>, usize) {
            PROBE.set(Some(Probe {
                volume,
                rename_errno,
                renames: 0,
            }));
            let result =
                super::exchange(super::Path::new("staged"), super::Path::new("destination"));
            (result, PROBE.take().unwrap().renames)
        }

        fn volume() -> Option<Volume> {
            let probe = PROBE.take();
            let volume = probe.as_ref().map(|probe| probe.volume);
            PROBE.set(probe);
            volume
        }

        fn rename_errno() -> Option<c_int> {
            let mut probe = PROBE.take();
            let errno = probe.as_mut().map(|probe| {
                probe.renames += 1;
                probe.rename_errno
            });
            PROBE.set(probe);
            errno
        }

        #[cfg(target_os = "macos")]
        pub(in crate::exchange_paths) unsafe fn getattrlist(
            path: *const c_char,
            request: *mut c_void,
            answer: *mut c_void,
            size: usize,
            options: u32,
        ) -> c_int {
            let Some((valid, supported)) = volume() else {
                return unsafe { ::libc::getattrlist(path, request, answer, size, options) };
            };

            #[repr(C)]
            struct Reply {
                length: u32,
                capabilities: vol_capabilities_attr_t,
            }
            assert_eq!(size, size_of::<Reply>());
            let mut reply = Reply {
                length: size as u32,
                capabilities: vol_capabilities_attr_t {
                    capabilities: [0; 4],
                    valid: [0; 4],
                },
            };
            reply.capabilities.valid[VOL_CAPABILITIES_INTERFACES] = valid;
            reply.capabilities.capabilities[VOL_CAPABILITIES_INTERFACES] = supported;
            unsafe { answer.cast::<Reply>().write(reply) };
            0
        }

        #[cfg(target_os = "macos")]
        pub(in crate::exchange_paths) unsafe fn renamex_np(
            from: *const c_char,
            to: *const c_char,
            flags: c_uint,
        ) -> c_int {
            match rename_errno() {
                None => unsafe { ::libc::renamex_np(from, to, flags) },
                Some(0) => 0,
                Some(errno) => {
                    unsafe { *__error() = errno };
                    -1
                }
            }
        }

        #[cfg(target_os = "linux")]
        pub(in crate::exchange_paths) unsafe fn statfs(
            path: *const c_char,
            answer: *mut ::libc::statfs,
        ) -> c_int {
            if let Some(magic) = volume() {
                // The caller zero-initialized the buffer. Only f_type is used.
                unsafe { (*answer).f_type = magic as _ };
                0
            } else {
                unsafe { ::libc::statfs(path, answer) }
            }
        }

        #[cfg(target_os = "linux")]
        pub(in crate::exchange_paths) unsafe fn syscall(
            number: c_long,
            from_fd: c_int,
            from: *const c_char,
            to_fd: c_int,
            to: *const c_char,
            flags: c_uint,
        ) -> c_long {
            match rename_errno() {
                None => unsafe { ::libc::syscall(number, from_fd, from, to_fd, to, flags) },
                Some(0) => 0,
                Some(errno) => {
                    unsafe { *__errno_location() = errno };
                    -1
                }
            }
        }
    }
}
