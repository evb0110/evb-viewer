//! Electron 44.9.1 uses Chromium's ProcessSingleton. Hold its profile claim
//! for the lifetime of the native owner, including preservation before quit.
//! Native-to-native launches use the ordinary instance protocol.
use std::{io, path::Path};

/// The startup error for this kind says that the app is already open.
pub(super) fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "EVB Viewer profile is already in use",
    )
}

#[cfg(windows)]
pub(super) type Claim = std::fs::File;

#[cfg(windows)]
pub(super) fn claim(
    profile: &Path,
    _: &Path,
    _: &dyn Fn(Option<&str>) -> bool,
) -> io::Result<Option<Claim>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::{
        Foundation::ERROR_SHARING_VIOLATION,
        Storage::FileSystem::{
            FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        },
    };

    let path = profile.join("lockfile");
    // Only a plain file is a leftover claim. A link to one is not a file here.
    match std::fs::symlink_metadata(&path) {
        Ok(found) if !found.is_file() => {
            return Err(io::Error::other("the profile lock is not a plain file"));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // The open handle is the claim, for Chromium too: it writes without write
    // sharing, so one opener wins. After a power cut the file stays without
    // a handle, and the next start takes it over.
    let opened = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    opened
        .map(Some)
        .map_err(|error| match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_SHARING_VIOLATION) => busy(),
            _ => error,
        })
}

#[cfg(unix)]
pub(super) use posix::{Claim, claim, receive};

#[cfg(all(test, windows))]
#[test]
fn chromium_lockfile_excludes_both_writers_and_disappears_on_close() {
    use std::{fs, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ};
    let profile = crate::store::testing::scratch("installed-owner");
    let path = profile.join("lockfile");
    let chromium = || {
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
    };
    let old = chromium().unwrap();
    let refused = claim(&profile, &profile, &|_| false).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    drop(old);
    let native = claim(&profile, &profile, &|_| false).unwrap();
    assert!(chromium().is_err());
    drop(native);
    assert!(!path.exists());
    fs::remove_dir_all(profile).unwrap();
}

#[cfg(all(test, windows))]
#[test]
fn a_lockfile_left_by_a_power_cut_is_taken_over_by_exactly_one_start() {
    use std::{fs, sync::Barrier, thread};
    let profile = crate::store::testing::scratch("installed-leftover");
    let path = profile.join("lockfile");
    for _ in 0..20 {
        fs::write(&path, b"").unwrap();
        let together = Barrier::new(2);
        let start = || {
            together.wait();
            claim(&profile, &profile, &|_| false)
        };
        let owners = thread::scope(|scope| {
            let other = scope.spawn(start);
            [start(), other.join().unwrap()]
        });
        assert_eq!(owners.iter().filter(|owner| owner.is_ok()).count(), 1);
        drop(owners);
        assert!(!path.exists());
    }
    fs::create_dir(&path).unwrap();
    assert!(claim(&profile, &profile, &|_| false).is_err());
    assert!(path.is_dir());
    fs::remove_dir(&path).unwrap();
    let other = profile.join("other-data");
    fs::write(&other, b"preserve").unwrap();
    // Making a link needs a right that some accounts do not have.
    if std::os::windows::fs::symlink_file(&other, &path).is_ok() {
        assert!(claim(&profile, &profile, &|_| false).is_err());
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(fs::read(&other).unwrap(), b"preserve");
    }
    fs::remove_dir_all(profile).unwrap();
}

#[cfg(unix)]
mod posix {
    use super::*;
    use crate::application::{
        Activation, MAX_FILES, argument,
        instance::{TIMEOUT, connect},
    };
    use futures::channel::mpsc::UnboundedSender;
    use std::{
        ffi::OsStr,
        fs,
        io::{Read, Write},
        os::unix::{ffi::OsStrExt, fs::symlink, net::UnixStream},
        path::PathBuf,
    };

    const LOCK: &str = "SingletonLock";
    const SOCKET: &str = "SingletonSocket";
    const COOKIE: &str = "SingletonCookie";

    // Chromium may reclaim a lock advertised by a non-Chromium process if
    // there's no answering socket. Advertise the already bound instance
    // endpoint and its matching cookies before competing for SingletonLock.
    #[derive(Default)]
    pub(in super::super) struct Claim(Vec<(PathBuf, PathBuf)>);

    impl Claim {
        fn link(&mut self, name: PathBuf, target: PathBuf) -> io::Result<()> {
            symlink(&target, &name)?;
            self.0.push((name, target));
            Ok(())
        }
    }

    impl Drop for Claim {
        fn drop(&mut self) {
            for (name, target) in self.0.iter().rev() {
                if fs::read_link(name).as_ref().ok() == Some(target) {
                    let _ = fs::remove_file(name);
                }
            }
        }
    }

    /// Every start needs a name for its lock, also on a computer without one.
    fn hostname() -> String {
        let mut name = [0u8; 256];
        // SAFETY: gethostname writes at most the supplied buffer length.
        let read = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
        std::ffi::CStr::from_bytes_until_nul(&name)
            .ok()
            .filter(|name| read && !name.is_empty())
            .map_or_else(
                || "localhost".into(),
                |name| name.to_string_lossy().into_owned(),
            )
    }

    fn link_if_present(path: &Path) -> io::Result<Option<PathBuf>> {
        match fs::read_link(path) {
            Ok(link) => Ok(Some(link)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Electron 0.1.637 runs as `evb-viewer` on Linux and `EVB Viewer` on macOS.
    /// A package update can rename or delete the program while it runs.
    fn is_viewer_name(name: &OsStr) -> bool {
        let name = name.to_string_lossy().to_lowercase().replace(' ', "-");
        let name = name.strip_suffix("-(deleted)").unwrap_or(&name);
        name == "evb-viewer" || name.starts_with("evb-viewer.")
    }

    fn exists(pid: libc::pid_t) -> bool {
        // SAFETY: signal zero checks existence without signalling the process.
        let answered = unsafe { libc::kill(pid, 0) } == 0;
        answered || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// After a restart the number in an old lock usually belongs to another
    /// program. A process which hides its name may still be the owner.
    #[cfg(not(target_os = "macos"))]
    fn is_live_viewer(pid: libc::pid_t) -> bool {
        if !exists(pid) {
            return false;
        }
        let process = PathBuf::from(format!("/proc/{pid}"));
        match (
            fs::read_link(process.join("exe")),
            fs::read(process.join("comm")),
        ) {
            (Ok(program), _) => program.file_name().is_some_and(is_viewer_name),
            // It has ended and only waits for its parent to notice.
            (Err(error), Ok(_)) if error.kind() == io::ErrorKind::NotFound => false,
            (Err(_), Ok(name)) => is_viewer_name(OsStr::from_bytes(name.trim_ascii_end())),
            (Err(_), Err(_)) => exists(pid),
        }
    }

    #[cfg(target_os = "macos")]
    fn is_live_viewer(pid: libc::pid_t) -> bool {
        if !exists(pid) {
            return false;
        }
        let mut program = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: proc_pidpath writes at most the supplied buffer length.
        let length =
            unsafe { libc::proc_pidpath(pid, program.as_mut_ptr().cast(), program.len() as u32) };
        match usize::try_from(length) {
            Ok(length) if length > 0 => Path::new(OsStr::from_bytes(&program[..length]))
                .file_name()
                .is_some_and(is_viewer_name),
            _ => io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH),
        }
    }

    /// Another computer can own a profile only where it can reach it. Only a
    /// file system known to belong to one computer rules that out.
    fn is_local(profile: &Path) -> bool {
        let Ok(path) = std::ffi::CString::new(profile.as_os_str().as_bytes()) else {
            return false;
        };
        let mut volume = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: a NUL-terminated path and a buffer of the type statfs fills.
        if unsafe { libc::statfs(path.as_ptr(), volume.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: statfs succeeded and zeroed memory is valid for its fields.
        is_local_kind(&unsafe { volume.assume_init() })
    }

    #[cfg(target_os = "macos")]
    fn is_local_kind(volume: &libc::statfs) -> bool {
        // SAFETY: statfs ends the name with NUL inside its array.
        let kind = unsafe { std::ffi::CStr::from_ptr(volume.f_fstypename.as_ptr()) };
        volume.f_flags & libc::MNT_LOCAL as u32 != 0
            && matches!(
                kind.to_bytes(),
                b"apfs" | b"hfs" | b"msdos" | b"exfat" | b"ntfs"
            )
    }

    #[cfg(not(target_os = "macos"))]
    fn is_local_kind(volume: &libc::statfs) -> bool {
        matches!(
            volume.f_type as u32,
            0xef53 // ext2, ext3, ext4
                | 0x5846_5342 // XFS
                | 0x9123_683e // Btrfs
                | 0x2fc1_2fc1 // ZFS
                | 0xf2f5_2010 // F2FS
                | 0xca45_1a4e // bcachefs
                | 0x3153_464a // JFS
                | 0x5265_4973 // ReiserFS
                | 0x3434 // NILFS2
                | 0x0102_1994 // tmpfs
                | 0x8584_58f6 // ramfs
                | 0x794c_7630 // overlay
                | 0xf15f // eCryptfs
                | 0x7366_746e // NTFS3
                | 0x5346_544e // NTFS
                | 0x4d44 // FAT
                | 0x2011_bab0 // exFAT
                | 0x4244 // HFS
                | 0x482b // HFS+
        )
    }

    enum Owner {
        /// The lock is a leftover, or there is none.
        Gone,
        Running,
        /// The lock can belong to a computer which this one cannot ask. None if
        /// that one would have the same name, as copies of one system do.
        Elsewhere(Option<String>),
    }

    /// Chromium's rule: a lock counts while its socket answers or its process
    /// is the app. Unlike Chromium, never stop or wait out a silent owner.
    fn owner(host: &str, local: bool, lock: Option<&Path>, socket: Option<&Path>) -> Owner {
        // One whose queue stays full is there too, although it hangs.
        if let Some(socket) = socket
            && connect(socket, TIMEOUT)
                .map_or_else(|error| error.kind() == io::ErrorKind::TimedOut, |_| true)
        {
            return Owner::Running;
        }
        let Some((name, pid)) = lock.and_then(Path::to_str).and_then(|s| s.rsplit_once('-')) else {
            return Owner::Gone;
        };
        let Some(pid) = pid.parse::<libc::pid_t>().ok().filter(|pid| *pid > 0) else {
            return Owner::Gone;
        };
        if pid.unsigned_abs() != std::process::id() && is_live_viewer(pid) {
            return Owner::Running;
        }
        // A Mac takes another name on another network, with the same disk.
        if local {
            Owner::Gone
        } else {
            Owner::Elsewhere((name != host).then(|| name.to_owned()))
        }
    }

    /// Asks before it takes over a lock that may be alive on another computer.
    /// False if the user leaves the profile to that computer.
    fn retire_dead_owner(
        profile: &Path,
        host: &str,
        local: bool,
        ask: &dyn Fn(Option<&str>) -> bool,
    ) -> io::Result<bool> {
        let lock = profile.join(LOCK);
        let socket = profile.join(SOCKET);
        let cookie = profile.join(COOKIE);
        let mut allowed = None;
        let (old, endpoint, token) = loop {
            let old = link_if_present(&lock)?;
            let endpoint = link_if_present(&socket)?;
            let token = link_if_present(&cookie)?;
            let answers = endpoint.as_ref().map(|socket| profile.join(socket));
            match owner(host, local, old.as_deref(), answers.as_deref()) {
                Owner::Running => return Err(busy()),
                // The answer counts only for the lock in the question. The
                // profile can change while the question is on the screen.
                Owner::Elsewhere(computer) if allowed != old => {
                    if !ask(computer.as_deref()) {
                        return Ok(false);
                    }
                    allowed = old;
                }
                Owner::Elsewhere(_) | Owner::Gone => break (old, endpoint, token),
            }
        };
        // Remove only the stale profile links. Never follow them or delete
        // anything in the previous process's temporary directory.
        for (name, expected) in [(socket, endpoint), (cookie, token), (lock, old)] {
            if let Some(target) = expected {
                if link_if_present(&name)?.as_ref() != Some(&target) {
                    return Err(busy());
                }
                fs::remove_file(name)?;
            }
        }
        Ok(true)
    }

    pub(in super::super) fn claim(
        profile: &Path,
        endpoint: &Path,
        ask: &dyn Fn(Option<&str>) -> bool,
    ) -> io::Result<Option<Claim>> {
        claim_on(profile, endpoint, is_local(profile), ask)
    }

    fn claim_on(
        profile: &Path,
        endpoint: &Path,
        local: bool,
        ask: &dyn Fn(Option<&str>) -> bool,
    ) -> io::Result<Option<Claim>> {
        let directory = endpoint.parent().ok_or_else(busy)?;
        let host = hostname();
        let id = directory
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_prefix("evb-next-"))
            .ok_or_else(busy)?;
        let cookie = PathBuf::from(format!("evb-native-{id}"));
        let mut claim = Claim::default();
        if !retire_dead_owner(profile, &host, local, ask)? {
            return Ok(None);
        }
        claim.link(directory.join(COOKIE), cookie.clone())?;
        claim.link(profile.join(COOKIE), cookie)?;
        claim.link(profile.join(SOCKET), endpoint.to_owned())?;
        claim.link(
            profile.join(LOCK),
            format!("{host}-{}", std::process::id()).into(),
        )?;
        for (name, target) in &claim.0 {
            if fs::read_link(name)? != *target {
                return Err(busy());
            }
        }
        Ok(Some(claim))
    }

    // Electron's feat_add_data_parameter_to_processsingleton.patch puts
    // argc before the arguments and a binary structured clone after them.
    // Only file arguments enter the normal open queue. Never decode the
    // private structured clone or execute switches from another process.
    fn urls(bytes: &[u8]) -> Option<Vec<String>> {
        let mut parts = bytes.strip_prefix(b"T\0")?.split(|b| *b == 0);
        let cwd = Path::new(OsStr::from_bytes(parts.next()?));
        let count: usize = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
        if !cwd.is_absolute() || count == 0 || count > 1024 {
            return None;
        }
        parts.next()?; // executable
        let mut files = Vec::new();
        let mut options = true;
        for _ in 1..count {
            let arg = parts.next()?;
            if options && arg.starts_with(b"-") {
                options = arg != b"--";
                continue;
            }
            let path = argument(OsStr::from_bytes(arg).to_owned(), cwd);
            if !path.is_absolute() || files.len() == MAX_FILES {
                return None;
            }
            files.push(url::Url::from_file_path(path).ok()?.into());
        }
        Some(files)
    }

    pub(in super::super) fn receive(
        mut stream: UnixStream,
        sender: &UnboundedSender<Activation>,
    ) -> io::Result<()> {
        let mut bytes = Vec::new();
        (&mut stream)
            .take(super::super::LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() <= super::super::LIMIT
            && let Some(files) = urls(&bytes)
        {
            let _ = sender.unbounded_send(Activation::Urls(files));
        }
        // ACK always means that the profile is occupied. An unsupported payload
        // cannot authorize a second writer.
        stream.write_all(b"ACK")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::application::instance::{self, activation_path};
        use crate::store::{fsio, testing::scratch};
        use std::{
            net::Shutdown,
            os::unix::{fs::DirBuilderExt, net::UnixListener},
        };

        struct Fixture {
            profile: PathBuf,
            endpoint: PathBuf,
            listener: UnixListener,
        }

        impl Fixture {
            fn new() -> Self {
                let profile = scratch("installed-instance");
                let endpoint = activation_path(&fsio::random_hex(16));
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(endpoint.parent().unwrap())
                    .unwrap();
                let listener = UnixListener::bind(&endpoint).unwrap();
                Self {
                    profile,
                    endpoint,
                    listener,
                }
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.endpoint.parent().unwrap());
                let _ = fs::remove_dir_all(&self.profile);
            }
        }

        /// A start on this computer's own disk, where there is nothing to ask.
        fn start(f: &Fixture) -> io::Result<Claim> {
            let ask = |_: Option<&str>| panic!("asked about a lock on a local disk");
            claim(&f.profile, &f.endpoint, &ask).map(Option::unwrap)
        }

        #[test]
        fn a_lock_of_another_computer_on_a_shared_disk_is_the_users_decision() {
            let f = Fixture::new();
            let lock = f.profile.join(LOCK);
            let shared =
                |ask: &dyn Fn(Option<&str>) -> bool| claim_on(&f.profile, &f.endpoint, false, ask);
            symlink("study-pc-1", &lock).unwrap();
            // Quit leaves everything as it was.
            let asked = std::cell::RefCell::new(Vec::new());
            let quit = |computer: Option<&str>| {
                asked.borrow_mut().push(computer.map(str::to_owned));
                false
            };
            assert!(shared(&quit).unwrap().is_none());
            assert_eq!(fs::read_link(&lock).unwrap(), Path::new("study-pc-1"));
            // An answer about one computer does not count for the next.
            let replaced = |computer: Option<&str>| {
                asked.borrow_mut().push(computer.map(str::to_owned));
                if computer == Some("study-pc") {
                    fs::remove_file(&lock).unwrap();
                    symlink("laptop-1", &lock).unwrap();
                }
                true
            };
            let owner = shared(&replaced).unwrap().unwrap();
            assert_eq!(
                *asked.borrow(),
                ["study-pc", "study-pc", "laptop"].map(|name| Some(name.to_owned()))
            );
            assert_eq!(
                fs::read_link(&lock).unwrap(),
                PathBuf::from(format!("{}-{}", hostname(), std::process::id()))
            );
            drop(owner);
            // Copies of one system have one name, so this name proves nothing.
            let same = PathBuf::from(format!("{}-1", hostname()));
            symlink(&same, &lock).unwrap();
            asked.borrow_mut().clear();
            assert!(shared(&quit).unwrap().is_none());
            assert_eq!(*asked.borrow(), [None]);
            assert_eq!(fs::read_link(&lock).unwrap(), same);
            assert!(shared(&|_| true).unwrap().is_some());
            // One that starts to answer during the question keeps its profile.
            symlink("study-pc-1", &lock).unwrap();
            let other = Fixture::new();
            let answers = |_: Option<&str>| {
                symlink(&other.endpoint, f.profile.join(SOCKET)).unwrap();
                true
            };
            assert!(shared(&answers).is_err());
            assert_eq!(fs::read_link(&lock).unwrap(), Path::new("study-pc-1"));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn only_file_systems_of_one_computer_are_local() {
            let local = |kind: u32| {
                // SAFETY: zeroed memory is valid for its fields.
                let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
                volume.f_type = kind as _;
                is_local_kind(&volume)
            };
            for kind in [0xef53, 0x5846_5342, 0x9123_683e, 0x794c_7630, 0xf15f] {
                assert!(local(kind), "{kind:#x}");
            }
            // NFS, CIFS, FUSE, Lustre, GPFS, GFS2, OCFS2, Ceph, unknown.
            for kind in [
                0x6969,
                0xff53_4d42,
                0x6573_5546,
                0x0bd0_0bd0,
                0x4750_4653,
                0x0116_1970,
                0x7461_636f,
                0x00c3_6400,
                0,
            ] {
                assert!(!local(kind), "{kind:#x}");
            }
        }

        #[test]
        fn an_electron_secondary_reaches_only_the_claimed_native_profile() {
            let f = Fixture::new();
            let owner = start(&f).unwrap();
            let socket = fs::read_link(f.profile.join(SOCKET)).unwrap();
            assert_eq!(
                fs::read_link(f.profile.join(COOKIE)).unwrap(),
                fs::read_link(socket.parent().unwrap().join(COOKIE)).unwrap()
            );
            let mut client = UnixStream::connect(socket).unwrap();
            instance::deadline(&client, std::time::Duration::from_secs(2)).unwrap();
            let (stream, _) = f.listener.accept().unwrap();
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            client.write_all("START\0/book shelf\x004\0EVB Viewer\0--no-sandbox\0a #1.pdf\0ܫܠܡܐ.djvu\x004\0x\0yz".as_bytes()).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
            instance::receive(stream, &tx, None).unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).unwrap();
            assert_eq!(reply, b"ACK");
            let Activation::Urls(files) = rx.try_recv().unwrap() else {
                panic!("no files")
            };
            let paths: Vec<_> = files
                .iter()
                .map(|s| crate::application::file_url(s).unwrap())
                .collect();
            assert_eq!(
                paths,
                [
                    PathBuf::from("/book shelf/a #1.pdf"),
                    PathBuf::from("/book shelf/ܫܠܡܐ.djvu")
                ]
            );
            assert!(rx.try_recv().is_err());
            drop(owner);
            assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 0);
        }

        /// Waits as a process with the installed app's name.
        #[test]
        #[ignore = "started by the test of a live owner"]
        fn waiting_viewer() {
            let mut stderr = io::stderr().lock();
            stderr.write_all(b"READY\n").unwrap();
            stderr.flush().unwrap();
            let _ = io::stdin().read(&mut [0]);
        }

        #[test]
        fn a_live_owner_is_never_replaced_whatever_its_lock_or_socket_says() {
            use std::io::{BufRead as _, BufReader};

            let f = Fixture::new();
            let lock = f.profile.join(LOCK);
            let program = f.profile.join("evb-viewer");
            crate::test_exec::copy_executable(&std::env::current_exe().unwrap(), &program);
            let mut viewer = std::process::Command::new(&program)
                .args(["--ignored", "--exact", "--nocapture"])
                .arg("application::instance::predecessor::posix::tests::waiting_viewer")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // Wait until the child has completed execve and entered `waiting_viewer`,
            // because glibc `posix_spawn` wakes the parent before Linux swaps `tsk->mm`
            // (so `/proc/<pid>/exe` can still point to the parent test binary).
            let mut lines = BufReader::new(viewer.stderr.take().unwrap()).lines();
            assert!(
                lines.any(|line| line.ok().as_deref() == Some("READY")),
                "waiting_viewer exited before signalling readiness"
            );
            let owners = [hostname(), "name-on-another-network".into()]
                .map(|host| PathBuf::from(format!("{host}-{}", viewer.id())));
            let refused = owners.iter().all(|owner| {
                symlink(owner, &lock).unwrap();
                let refused = start(&f).is_err();
                let kept = fs::read_link(&lock).ok().as_ref() == Some(owner);
                let _ = fs::remove_file(&lock);
                refused && kept
            });
            viewer.kill().unwrap();
            // Ended, but not yet collected by its parent.
            // SAFETY: P_PID waits for this child and WNOWAIT leaves it unreaped.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            loop {
                let waited = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        viewer.id() as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOWAIT,
                    )
                };
                if waited == 0 {
                    break;
                }
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
            }
            symlink(&owners[0], &lock).unwrap();
            let replaced = start(&f).map(drop);
            viewer.wait().unwrap();
            assert!(refused, "a running viewer lost its profile");
            replaced.unwrap();

            // A socket which answers belongs to a running app, whatever else is there.
            let other = Fixture::new();
            symlink(&other.endpoint, f.profile.join(SOCKET)).unwrap();
            assert!(start(&f).is_err());
            symlink("unparseable", &lock).unwrap();
            assert!(start(&f).is_err());
            assert_eq!(fs::read_link(&lock).unwrap(), Path::new("unparseable"));
            fs::remove_file(&lock).unwrap();
            fs::remove_file(f.profile.join(SOCKET)).unwrap();
            fs::write(&lock, b"not a link").unwrap();
            assert!(start(&f).is_err());
            assert_eq!(fs::read(lock).unwrap(), b"not a link");
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn an_owner_that_hangs_with_a_full_queue_is_refused_in_time() {
            let f = Fixture::new();
            let endpoint = activation_path(&fsio::random_hex(16));
            let hung = instance::tests::full_queue(&endpoint);
            let socket = f.profile.join(SOCKET);
            symlink(&endpoint, &socket).unwrap();
            let profile = f.profile.clone();
            let own = f.endpoint.clone();
            let error =
                instance::tests::soon(move || claim(&profile, &own, &|_| true).err().unwrap());
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert_eq!(fs::read_link(&socket).unwrap(), endpoint);
            drop(hung);
            fs::remove_dir_all(endpoint.parent().unwrap()).unwrap();
        }

        #[test]
        fn a_claim_left_by_a_crash_or_power_cut_never_stops_a_start() {
            let f = Fixture::new();
            let mut unrelated = std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap();
            let gone = "/tmp/.org.chromium.Chromium.absent/SingletonSocket";
            let starts: Vec<_> = [
                // The number now belongs to another program, or to this start.
                Some(format!("{}-{}", hostname(), unrelated.id())),
                Some(format!("{}-{}", hostname(), std::process::id())),
                // PID 1 belongs to another user.
                Some(format!("{}-1", hostname())),
                Some(format!("name-on-another-network-{}", unrelated.id())),
                Some("name-on-another-network-1".into()),
                Some("unparseable".into()),
                None,
            ]
            .into_iter()
            .map(|lock| {
                symlink(gone, f.profile.join(SOCKET)).unwrap();
                symlink("1234567890", f.profile.join(COOKIE)).unwrap();
                if let Some(lock) = &lock {
                    symlink(lock, f.profile.join(LOCK)).unwrap();
                }
                let start = start(&f).map(drop);
                for name in [LOCK, SOCKET, COOKIE] {
                    let _ = fs::remove_file(f.profile.join(name));
                }
                (lock, start)
            })
            .collect();
            unrelated.kill().unwrap();
            unrelated.wait().unwrap();
            for (lock, start) in starts {
                assert!(start.is_ok(), "{lock:?}: {start:?}");
            }
        }

        #[test]
        fn the_installed_app_is_known_by_name_also_while_it_is_replaced() {
            for name in [
                "evb-viewer",
                "EVB Viewer",
                "evb-viewer (deleted)",
                "evb-viewer.dpkg-tmp (deleted)",
            ] {
                assert!(is_viewer_name(OsStr::new(name)), "{name}");
            }
            for name in ["evb-viewer-next", "electron", "systemd", ""] {
                assert!(!is_viewer_name(OsStr::new(name)), "{name}");
            }
        }

        #[test]
        fn a_dead_local_owner_can_be_replaced_without_following_its_links() {
            let f = Fixture::new();
            let old = f.profile.join("other-data");
            fs::write(&old, b"preserve").unwrap();
            let mut exited = std::process::Command::new("/usr/bin/true").spawn().unwrap();
            let pid = exited.id();
            assert!(exited.wait().unwrap().success());
            symlink(format!("{}-{pid}", hostname()), f.profile.join(LOCK)).unwrap();
            symlink(&old, f.profile.join(SOCKET)).unwrap();
            symlink("123", f.profile.join(COOKIE)).unwrap();
            let owner = start(&f).unwrap();
            assert_eq!(fs::read(&old).unwrap(), b"preserve");
            fs::remove_file(f.profile.join(COOKIE)).unwrap();
            symlink("successor", f.profile.join(COOKIE)).unwrap();
            drop(owner);
            assert_eq!(
                fs::read_link(f.profile.join(COOKIE)).unwrap(),
                Path::new("successor")
            );
            // A cookie alone belongs to nobody.
            assert!(start(&f).is_ok());
        }

        #[test]
        fn interrupted_claim_and_invalid_notifications_do_not_grant_ownership() {
            let f = Fixture::new();
            let id = fsio::random_hex(16);
            symlink(format!("evb-native-{id}"), f.profile.join(COOKIE)).unwrap();
            symlink(activation_path(&id), f.profile.join(SOCKET)).unwrap();
            let _owner = start(&f).unwrap();
            for payload in [
                b"T\0relative\x001\0app".as_slice(),
                b"T\0/tmp\0-1\0app",
                b"T\0/tmp\x003\0app\0file",
                b"T\0/tmp\x002\0app\0file://other/file.pdf",
            ] {
                assert!(urls(payload).is_none());
            }
        }
    }
}
