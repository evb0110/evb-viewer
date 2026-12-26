//! The profile owns one local activation endpoint. The second process sends
//! file URLs, for opening or for the Combine list, or the count of a refused batch, never command-line options.
//! No network listener, periodic timer or stored document list is needed.
mod predecessor;
use super::Inbox;
use crate::store::fsio;
#[cfg(unix)]
use std::os::unix::{
    fs::DirBuilderExt,
    net::{UnixListener, UnixStream},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use super::{Activation, MAX_FILES};

const LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);
/// Explorer starts a process for every selected picture at once, and one of them has to start the app.
const COMBINE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Instance {
    predecessor: Option<predecessor::Claim>,
    lock: File,
    stopping: Arc<AtomicBool>,
    endpoint: PathBuf,
    ready: PathBuf,
}

fn activation_path(id: &str) -> PathBuf {
    // AF_UNIX names have a short byte limit. A user's home can be very long,
    // and macOS's randomized user temporary folder is already 50+ bytes.
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(windows)]
    let base = std::env::temp_dir();
    socket_path(&base, id)
}

fn socket_path(base: &Path, id: &str) -> PathBuf {
    let path = base.join(format!("evb-next-{id}")).join("open");
    #[cfg(any(windows, test))]
    if path.as_os_str().as_encoded_bytes().len() >= 108 {
        return base.join(format!("e-{}", &id[..12])).join("o");
    }
    path
}

fn listen(endpoint: &Path) -> io::Result<UnixListener> {
    let directory = endpoint.parent().ok_or_else(|| fsio::invalid("endpoint"))?;
    if let Some(base) = directory.parent() {
        fs::create_dir_all(base)?;
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(false).create(directory)?;
    UnixListener::bind(endpoint)
}

fn deadline(stream: &UnixStream, timeout: Duration) -> io::Result<()> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))
}

/// `UnixStream::connect` waits without a limit while the queue of the other process is full. A thread
/// that connects after `timeout` has sent nothing, and closes the connection again.
fn connect(endpoint: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let (tx, rx) = mpsc::channel();
    let endpoint = endpoint.to_owned();
    thread::Builder::new()
        .name("evb-connect".into())
        .spawn(move || {
            let _ = tx.send(UnixStream::connect(endpoint));
        })?;
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

fn receive(mut stream: UnixStream, sender: &Inbox) -> io::Result<()> {
    deadline(&stream, TIMEOUT)?;
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    #[cfg(unix)]
    if &len == b"STAR" {
        return predecessor::receive(stream, sender);
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > LIMIT {
        return Err(io::Error::other("oversized activation"));
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    let activation = serde_json::from_slice(&bytes)?;
    match &activation {
        Activation::Urls(files) | Activation::Combine { combine: files }
            if files.len() <= MAX_FILES => {}
        Activation::OverLimit { attempted } if *attempted as usize > MAX_FILES => {}
        _ => return Err(io::Error::other("invalid activation count")),
    }
    stream.write_all(if sender.send(activation).is_ok() {
        b"ok"
    } else {
        b"qt"
    })
}

/// True if this process acquired the lock, false if another accepted the batch.
fn forward_or_claim(
    lock: &File,
    ready: &Path,
    paths: &[PathBuf],
    combine: bool,
) -> io::Result<bool> {
    let activation = if paths.len() > MAX_FILES {
        Activation::OverLimit {
            attempted: u32::try_from(paths.len()).map_err(io::Error::other)?,
        }
    } else {
        let urls = paths
            .iter()
            // One malformed argument is a rejected item, not a rejected batch.
            // An empty string is never a valid file URL at the receiving end.
            .map(|path| {
                url::Url::from_file_path(path)
                    .map(String::from)
                    .unwrap_or_default()
            })
            .collect();
        if combine {
            Activation::Combine { combine: urls }
        } else {
            Activation::Urls(urls)
        }
    };
    let bytes = serde_json::to_vec(&activation)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("activation too large"));
    }
    let timeout = if combine { COMBINE_TIMEOUT } else { TIMEOUT };
    let mut until = Instant::now() + timeout;
    let mut retiring = None;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(true),
            Err(fs::TryLockError::Error(error)) => return Err(error),
            Err(fs::TryLockError::WouldBlock) => {}
        }
        let Some(left) = until.checked_duration_since(Instant::now()) else {
            return Err(io::ErrorKind::TimedOut.into());
        };
        let id = fs::read_to_string(ready).unwrap_or_default();
        if id.len() == 32
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && retiring.as_ref() != Some(&id)
            && let Ok(mut stream) = connect(&activation_path(&id), left.min(timeout))
        {
            deadline(&stream, timeout)?;
            let mut ack = [0; 2];
            let result = stream
                .write_all(&(bytes.len() as u32).to_le_bytes())
                .and_then(|_| stream.write_all(&bytes))
                .and_then(|_| stream.read_exact(&mut ack));
            match result {
                Ok(()) if &ack == b"ok" => return Ok(false),
                Ok(()) if &ack == b"qt" => {
                    if retiring.is_none() {
                        until = Instant::now() + crate::jobs::shutdown::Clocks::BASE.fatal();
                    }
                    retiring = Some(id);
                }
                Ok(()) => return Err(io::Error::other("activation refused")),
                // The old socket can close before its ready file disappears.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionAborted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
}

impl Instance {
    /// Only an installed owner also holds the predecessor's claim. Use its
    /// own profile path as the sole input to installed store selection.
    pub(crate) fn installed_profile(&self) -> Option<&Path> {
        self.predecessor.as_ref().and(self.ready.parent())
    }

    /// None if the running app took the files, or the user chose to quit.
    pub(super) fn claim(
        profile: &Path,
        paths: &[PathBuf],
        combine: bool,
        sender: Arc<Inbox>,
    ) -> io::Result<Option<Self>> {
        let installed = crate::version::product_name() != crate::version::NEXT_NAME;
        Self::claim_as(
            profile,
            paths,
            combine,
            sender,
            installed,
            &super::startup::open_anyway,
        )
    }

    fn claim_as(
        profile: &Path,
        paths: &[PathBuf],
        combine: bool,
        sender: Arc<Inbox>,
        installed: bool,
        open_anyway: &dyn Fn(Option<&str>) -> bool,
    ) -> io::Result<Option<Self>> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        let lock_path = profile.join("native-instance.lock");
        fsio::assert_no_symlink(&lock_path)?;
        builder.recursive(true).create(profile)?;
        let ready = profile.join("native-instance");
        fsio::assert_no_symlink(&ready)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                if !forward_or_claim(&lock, &ready, paths, combine).map_err(|error| {
                    stderr_line!("evb-viewer-next: the open app does not answer: {error}");
                    predecessor::busy()
                })? {
                    return Ok(None);
                }
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        let id = fsio::random_hex(16);
        let endpoint = activation_path(&id);
        let stopping = Arc::new(AtomicBool::new(false));
        let mut owner = Self {
            predecessor: None,
            lock,
            endpoint,
            ready,
            stopping: stopping.clone(),
        };
        let listener = listen(&owner.endpoint);
        // Only the files of a second start need the endpoint on Windows. A long
        // or unusable temporary folder must not stop every start.
        #[cfg(windows)]
        let listener = listener
            .inspect_err(|error| {
                stderr_line!("evb-viewer-next: a second start cannot reach this one: {error}")
            })
            .ok();
        // Electron looks for the endpoint before it respects the profile claim.
        #[cfg(unix)]
        let listener = Some(listener.map_err(|error| {
            let temporary = owner.endpoint.ancestors().nth(2);
            fsio::at(temporary.expect("the endpoint has a folder"), error)
        })?);
        // The native instance lock serializes native launches. Installed builds
        // must also exclude the outgoing client before loading any settings.
        if installed {
            let claim = predecessor::claim(profile, &owner.endpoint, open_anyway)?;
            if claim.is_none() {
                return Ok(None);
            }
            owner.predecessor = claim;
        }
        let Some(listener) = listener else {
            return Ok(Some(owner));
        };
        fsio::write_atomic(&owner.ready, id.as_bytes())?;
        thread::Builder::new()
            .name("evb-activation".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    // Windows reports a process that gave up while it waited here.
                    let Ok(stream) = stream else {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    };
                    let _ = receive(stream, &sender);
                }
            })?;
        Ok(Some(owner))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        drop(self.predecessor.take());
        let _ = fs::remove_file(&self.ready);
        self.stopping.store(true, Ordering::Release);
        // Wakes the thread that listens, unless its queue is full: then it is awake or it hangs.
        let _ = connect(&self.endpoint, Duration::from_millis(250));
        let _ = fs::remove_file(&self.endpoint);
        let _ = fs::remove_dir(self.endpoint.parent().unwrap());
        // A fork in another thread can keep the file open until exec. Release
        // the profile here, after removing the old endpoint, even in that case.
        let _ = self.lock.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q85_activation_socket_uses_the_old_name_until_it_exceeds_the_byte_limit() {
        let id = "0123456789abcdef0123456789abcdef";
        for (name, fits) in [
            ("a".repeat(60), true),
            ("a".repeat(61), false),
            ("a".repeat(90), false),
            ("я".repeat(31), false),
        ] {
            let base = Path::new(&name);
            let endpoint = socket_path(base, id);
            let expected = if fits {
                base.join(format!("evb-next-{id}")).join("open")
            } else {
                base.join("e-0123456789ab").join("o")
            };
            assert_eq!(endpoint, expected);
            assert!(endpoint.as_os_str().as_encoded_bytes().len() < 108);
        }
    }

    #[test]
    fn an_oversized_invocation_delivers_only_the_distinct_count_to_the_owner() {
        let profile = crate::store::testing::scratch("oversized-activation");
        let (tx, _signals) = Inbox::new();
        let rx = tx.clone();
        let first = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        let count = MAX_FILES + 5;
        let paths = (0..count)
            .flat_map(|i| std::iter::repeat_n(profile.join(format!("{i}.pdf")), 2))
            .collect();
        let input = super::super::distinct(paths);
        let (tx, _) = Inbox::new();
        let forwarded = Instance::claim(&profile, &input, false, tx);
        drop(first);
        fs::remove_dir_all(profile).unwrap();
        assert!(forwarded.unwrap().is_none());
        assert_eq!(input.len(), count);
        assert!(matches!(
            rx.take().unwrap(),
            Activation::OverLimit { attempted } if attempted as usize == count
        ));
        assert!(rx.take().is_none());
    }

    #[test]
    fn pictures_sent_one_process_each_all_arrive_while_the_owner_starts() {
        let profile = crate::store::testing::scratch("combine-activation");
        // Nothing reads the channel yet, and the processes come many at a time.
        let (tx, _signals) = Inbox::new();
        let rx = tx.clone();
        let first = Instance::claim(&profile, &[], true, tx).unwrap().unwrap();
        let mut pictures: Vec<_> = (0..300)
            .map(|i| profile.join(format!("scan {i}.png")))
            .collect();
        for batch in pictures.chunks(50) {
            thread::scope(|scope| {
                for picture in batch {
                    let profile = &profile;
                    scope.spawn(move || {
                        let (tx, _) = Inbox::new();
                        let one = std::slice::from_ref(picture);
                        assert!(Instance::claim(profile, one, true, tx).unwrap().is_none());
                    });
                }
            });
        }
        let mut received = Vec::new();
        while let Some(Activation::Combine { combine }) = rx.take() {
            received.extend(combine.iter().filter_map(|url| super::super::file_url(url)));
        }
        drop(first);
        fs::remove_dir_all(&profile).unwrap();
        pictures.sort();
        received.sort();
        assert_eq!(received, pictures);
    }

    #[test]
    fn malformed_limit_markers_are_never_delivered_or_acknowledged() {
        let profile = crate::store::testing::scratch("invalid-activation");
        let (tx, _signals) = Inbox::new();
        let rx = tx.clone();
        let first = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        for payload in [
            serde_json::json!({"attempted": MAX_FILES}),
            serde_json::json!({"attempted": -1}),
            serde_json::json!({"attempted": "70"}),
            serde_json::json!({"attempted": 1_u64 << 32}),
            serde_json::json!({"attempted": 70, "urls": ["file:///extra.pdf"]}),
            serde_json::json!(vec!["file:///file.pdf"; MAX_FILES + 1]),
            serde_json::json!({"combine": vec!["file:///a.png"; MAX_FILES + 1]}),
            serde_json::Value::Null,
        ] {
            let bytes = serde_json::to_vec(&payload).unwrap();
            let mut stream = UnixStream::connect(&first.endpoint).unwrap();
            deadline(&stream, TIMEOUT).unwrap();
            stream
                .write_all(&(bytes.len() as u32).to_le_bytes())
                .unwrap();
            stream.write_all(&bytes).unwrap();
            assert!(stream.read_exact(&mut [0; 2]).is_err(), "{payload}");
            assert!(rx.take().is_none(), "{payload}");
        }
        drop(first);
        fs::remove_dir_all(profile).unwrap();
    }

    /// A process that hangs: the next connection to `endpoint` waits until these are gone. macOS
    /// refuses it instead.
    #[cfg(target_os = "linux")]
    pub(super) fn full_queue(endpoint: &Path) -> (UnixListener, UnixStream) {
        use std::os::fd::AsRawFd;
        let listener = listen(endpoint).unwrap();
        // SAFETY: the listener owns this socket. A second call only changes the length of the queue.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let first = UnixStream::connect(endpoint).unwrap();
        (listener, first)
    }

    /// The answer of `work`, which must not wait for good.
    #[cfg(target_os = "linux")]
    pub(super) fn soon<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || tx.send(work()));
        rx.recv_timeout(Duration::from_secs(20))
            .expect("it waits for a process that hangs")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_start_beside_an_app_that_hangs_says_that_it_is_open() {
        let profile = crate::store::testing::scratch("instance-hangs");
        let lock = File::create(profile.join("native-instance.lock")).unwrap();
        lock.try_lock().unwrap();
        let id = fsio::random_hex(16);
        fs::write(profile.join("native-instance"), &id).unwrap();
        let endpoint = activation_path(&id);
        let hung = full_queue(&endpoint);
        let start = profile.clone();
        let error = soon(move || {
            let (tx, _) = Inbox::new();
            Instance::claim(&start, &[], false, tx).err().unwrap()
        });
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        drop(hung);
        fs::remove_dir_all(endpoint.parent().unwrap()).unwrap();
        fs::remove_dir_all(profile).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_app_ends_while_its_own_queue_is_full() {
        let profile = crate::store::testing::scratch("instance-end");
        let endpoint = activation_path(&fsio::random_hex(16));
        let hung = full_queue(&endpoint);
        let owner = Instance {
            predecessor: None,
            lock: File::create(profile.join("native-instance.lock")).unwrap(),
            stopping: Arc::default(),
            ready: profile.join("native-instance"),
            endpoint: endpoint.clone(),
        };
        soon(move || drop(owner));
        assert!(!endpoint.exists());
        drop(hung);
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn a_missing_temporary_folder_is_made_again() {
        let base = crate::store::testing::scratch("temp");
        drop(listen(&base.join("gone").join("e").join("o")).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    /// Runs with the environment `an_unusable_temporary_folder_does_not_stop_a_start` gives it.
    #[cfg(windows)]
    #[test]
    #[ignore = "started by the test of an unusable temporary folder"]
    fn start_with_an_unusable_temporary_folder() {
        let profile = PathBuf::from(std::env::var_os("EVB_TEST_PROFILE").unwrap());
        assert!(listen(&activation_path(&fsio::random_hex(16))).is_err());
        let (tx, _rx) = Inbox::new();
        let owner = Instance::claim_as(&profile, &[], false, tx, true, &|_| false).unwrap();
        assert!(owner.is_some());
        let (tx, _rx) = Inbox::new();
        let second = Instance::claim_as(&profile, &[], false, tx, true, &|_| false)
            .err()
            .unwrap();
        assert_eq!(second.kind(), io::ErrorKind::WouldBlock);
    }

    #[cfg(windows)]
    #[test]
    fn an_unusable_temporary_folder_does_not_stop_a_start() {
        let profile = crate::store::testing::scratch("instance-temp");
        let long = profile.join("t".repeat(110));
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact"])
            .arg("application::instance::tests::start_with_an_unusable_temporary_folder")
            .env("EVB_TEST_PROFILE", &profile)
            .env("TMP", &long)
            .env("TEMP", &long)
            .output()
            .unwrap();
        fs::remove_dir_all(profile).unwrap();
        let output = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success() && output.contains("1 passed"),
            "{output}"
        );
    }

    #[test]
    fn two_starts_at_once_after_a_power_cut_give_one_owner_and_one_activation() {
        let profile = crate::store::testing::scratch("instance-power-cut");
        for _ in 0..10 {
            #[cfg(windows)]
            fs::write(profile.join("lockfile"), b"").unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink("former-name-1", profile.join("SingletonLock")).unwrap();
            let (tx, _signals) = Inbox::new();
            let rx = tx.clone();
            let together = std::sync::Barrier::new(2);
            let start = |tx| {
                together.wait();
                Instance::claim_as(&profile, &[profile.join("a.pdf")], false, tx, true, &|_| {
                    false
                })
            };
            let other = tx.clone();
            let starts = thread::scope(|scope| {
                let second = scope.spawn(|| start(other));
                [start(tx), second.join().unwrap()]
            })
            .map(Result::unwrap);
            assert_eq!(starts.iter().flatten().count(), 1);
            assert!(matches!(rx.take(), Some(Activation::Urls(urls)) if urls.len() == 1));
        }
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn another_invocation_transfers_one_ordered_batch_and_cannot_become_a_writer() {
        let profile = crate::store::testing::scratch("instance");
        let (tx, _signals) = Inbox::new();
        let rx = tx.clone();
        let first = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        let input = [
            profile.join("a #1.pdf"),
            PathBuf::new(),
            profile.join("ܫܠܡܐ.djvu"),
        ];
        let (tx, _) = Inbox::new();
        assert!(
            Instance::claim(&profile, &input, false, tx)
                .unwrap()
                .is_none()
        );
        let Some(Activation::Urls(batch)) = rx.take() else {
            panic!("activation missing")
        };
        let paths: Vec<_> = batch
            .iter()
            .map(|item| super::super::file_url(item).unwrap_or_default())
            .collect();
        assert_eq!(paths, input);
        assert!(rx.take().is_none());
        drop(rx);
        // A concurrent fork holds this same open file description until exec.
        #[cfg(unix)]
        let _inherited = first.lock.try_clone().unwrap();
        drop(first);
        let (tx, _) = Inbox::new();
        assert!(Instance::claim(&profile, &[], false, tx).unwrap().is_some());
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn closing_the_inbox_hands_off_queued_opens_and_refuses_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let (inbox, _signals) = Inbox::new();
        let owner = Instance::claim(profile, &[], false, inbox.clone())
            .unwrap()
            .unwrap();
        let path = profile.join("before.pdf");
        assert!(
            Instance::claim(profile, std::slice::from_ref(&path), false, Inbox::new().0)
                .unwrap()
                .is_none()
        );
        let mut pending = inbox.stop();
        let Some(Activation::Urls(urls)) = pending.pop_front() else {
            panic!("queued open was lost")
        };
        assert_eq!(super::super::file_url(&urls[0]), Some(path));
        assert!(pending.is_empty());
        assert!(inbox.take().is_none());
        let mut stream = UnixStream::connect(&owner.endpoint).unwrap();
        deadline(&stream, TIMEOUT).unwrap();
        let bytes = br#"["file:///after.pdf"]"#;
        stream
            .write_all(&(bytes.len() as u32).to_le_bytes())
            .unwrap();
        stream.write_all(bytes).unwrap();
        let mut ack = [0; 2];
        stream.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"qt");
        assert!(inbox.take().is_none());
    }

    #[test]
    fn a_second_start_claims_the_profile_after_the_owner_refuses_an_open() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let lock = File::create(profile.join("native-instance.lock")).unwrap();
        lock.try_lock().unwrap();
        let id = fsio::random_hex(16);
        let endpoint = activation_path(&id);
        let listener = listen(&endpoint).unwrap();
        fs::write(profile.join("native-instance"), id).unwrap();
        let owner = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            deadline(&stream, TIMEOUT).unwrap();
            let mut len = [0; 4];
            stream.read_exact(&mut len).unwrap();
            let mut bytes = vec![0; u32::from_le_bytes(len) as usize];
            stream.read_exact(&mut bytes).unwrap();
            stream.write_all(b"qt").unwrap();
            lock.unlock().unwrap();
        });
        let result = Instance::claim(profile, &[profile.join("later.pdf")], false, Inbox::new().0);
        owner.join().unwrap();
        fs::remove_dir_all(endpoint.parent().unwrap()).unwrap();
        assert!(result.unwrap().is_some());
    }
}
