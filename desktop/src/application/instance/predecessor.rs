//! Electron 44.9.1 uses Chromium's ProcessSingleton. Hold its profile claim
//! for the lifetime of the native owner, including preservation before quit.
//! Native-to-native launches use the ordinary instance protocol.
use std::{io, path::Path};

#[cfg(windows)]
pub(super) type Claim = std::fs::File;

#[cfg(windows)]
pub(super) fn claim(profile: &Path, _: &Path) -> io::Result<Claim> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ};

    // The predecessor opens lockfile for writing without write sharing.
    // CREATE_NEW also refuses an unexpected, unlocked file or reparse point.
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(profile.join("lockfile"))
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
    assert!(claim(&profile, &profile).is_err());
    drop(old);
    let native = claim(&profile, &profile).unwrap();
    assert!(chromium().is_err());
    drop(native);
    assert!(!path.exists());
    fs::write(&path, b"unexpected").unwrap();
    assert!(claim(&profile, &profile).is_err());
    assert_eq!(fs::read(path).unwrap(), b"unexpected");
    fs::remove_dir_all(profile).unwrap();
}

#[cfg(unix)]
mod posix {
    use super::*;
    use crate::application::{Activation, MAX_FILES, argument};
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

    fn hostname() -> io::Result<String> {
        let mut name = [0u8; 256];
        // SAFETY: gethostname writes at most the supplied buffer length.
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        std::ffi::CStr::from_bytes_until_nul(&name)
            .ok()
            .and_then(|name| name.to_str().ok())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("invalid host name"))
    }

    fn link_if_present(path: &Path) -> io::Result<Option<PathBuf>> {
        match fs::read_link(path) {
            Ok(link) => Ok(Some(link)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn busy() -> io::Error {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "EVB Viewer profile is already in use",
        )
    }

    fn retire_dead_owner(profile: &Path, host: &str) -> io::Result<()> {
        let lock = profile.join(LOCK);
        let socket = profile.join(SOCKET);
        let cookie = profile.join(COOKIE);
        let old = link_if_present(&lock)?;
        let endpoint = link_if_present(&socket)?;
        let token = link_if_present(&cookie)?;
        if let Some(target) = &old {
            let pid = target
                .to_str()
                .and_then(|s| s.rsplit_once('-'))
                .filter(|(name, _)| *name == host)
                .and_then(|(_, pid)| pid.parse::<libc::pid_t>().ok())
                .filter(|pid| *pid > 0)
                .ok_or_else(busy)?;
            // SAFETY: signal zero checks existence without signalling the process.
            if unsafe { libc::kill(pid, 0) } == 0
                || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            {
                return Err(busy());
            }
        } else if endpoint.is_some() || token.is_some() {
            // A native process can die between publishing its cookie and
            // taking the lock. The native file lock excludes a live sibling.
            let Some(id) = token
                .as_deref()
                .and_then(Path::to_str)
                .and_then(|s| s.strip_prefix("evb-native-"))
                .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            else {
                return Err(busy());
            };
            if endpoint
                .as_ref()
                .is_some_and(|p| *p != super::super::activation_path(id))
            {
                return Err(busy());
            }
        }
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
        Ok(())
    }

    pub(in super::super) fn claim(profile: &Path, endpoint: &Path) -> io::Result<Claim> {
        let directory = endpoint.parent().ok_or_else(busy)?;
        let host = hostname()?;
        let id = directory
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_prefix("evb-next-"))
            .ok_or_else(busy)?;
        let cookie = PathBuf::from(format!("evb-native-{id}"));
        let mut claim = Claim::default();
        retire_dead_owner(profile, &host)?;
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
        Ok(claim)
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

        #[test]
        fn an_electron_secondary_reaches_only_the_claimed_native_profile() {
            let f = Fixture::new();
            let owner = claim(&f.profile, &f.endpoint).unwrap();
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
            instance::receive(stream, &tx).unwrap();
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

        #[test]
        fn a_live_foreign_or_unknown_claim_is_never_replaced() {
            let f = Fixture::new();
            let lock = f.profile.join(LOCK);
            for target in [
                format!("{}-{}", hostname().unwrap(), std::process::id()),
                "remote-host-373".into(),
                "unparseable".into(),
            ] {
                symlink(&target, &lock).unwrap();
                assert!(claim(&f.profile, &f.endpoint).is_err());
                assert_eq!(fs::read_link(&lock).unwrap(), PathBuf::from(target));
                fs::remove_file(&lock).unwrap();
            }
            fs::write(&lock, b"not a link").unwrap();
            assert!(claim(&f.profile, &f.endpoint).is_err());
            assert_eq!(fs::read(lock).unwrap(), b"not a link");
        }

        #[test]
        fn a_dead_local_owner_can_be_replaced_without_following_its_links() {
            let f = Fixture::new();
            let old = f.profile.join("other-data");
            fs::write(&old, b"preserve").unwrap();
            let mut exited = std::process::Command::new("/usr/bin/true").spawn().unwrap();
            let pid = exited.id();
            assert!(exited.wait().unwrap().success());
            symlink(
                format!("{}-{pid}", hostname().unwrap()),
                f.profile.join(LOCK),
            )
            .unwrap();
            symlink(&old, f.profile.join(SOCKET)).unwrap();
            symlink("123", f.profile.join(COOKIE)).unwrap();
            let owner = claim(&f.profile, &f.endpoint).unwrap();
            assert_eq!(fs::read(&old).unwrap(), b"preserve");
            fs::remove_file(f.profile.join(COOKIE)).unwrap();
            symlink("successor", f.profile.join(COOKIE)).unwrap();
            drop(owner);
            assert_eq!(
                fs::read_link(f.profile.join(COOKIE)).unwrap(),
                Path::new("successor")
            );
            assert!(claim(&f.profile, &f.endpoint).is_err());
        }

        #[test]
        fn interrupted_claim_and_invalid_notifications_do_not_grant_ownership() {
            let f = Fixture::new();
            let id = fsio::random_hex(16);
            symlink(format!("evb-native-{id}"), f.profile.join(COOKIE)).unwrap();
            symlink(activation_path(&id), f.profile.join(SOCKET)).unwrap();
            let _owner = claim(&f.profile, &f.endpoint).unwrap();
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
