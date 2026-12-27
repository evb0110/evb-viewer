//! The profile owns one local activation endpoint. The second process sends
//! file URLs, for opening or for the Combine list, or the count of a refused batch, never command-line options.
//! No network listener, periodic timer or stored document list is needed.
pub(crate) mod handoff;
#[cfg(test)]
mod paired;
mod predecessor;
use crate::store::fsio;
use futures::channel::mpsc::UnboundedSender;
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
        Arc, Mutex, PoisonError,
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
    predecessor: Mutex<Option<predecessor::Claim>>,
    is_released: AtomicBool,
    lock: File,
    stopping: Arc<AtomicBool>,
    endpoint: PathBuf,
    ready: PathBuf,
    server: Option<Arc<handoff::Server>>,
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

fn receive(
    mut stream: UnixStream,
    sender: &UnboundedSender<Activation>,
    server: Option<&Arc<handoff::Server>>,
) -> io::Result<()> {
    deadline(&stream, TIMEOUT)?;
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    #[cfg(unix)]
    if &len == b"STAR" {
        return predecessor::receive(stream, sender);
    }
    if &len == b"EVB1" {
        return server
            .ok_or_else(|| fsio::invalid("not Stable"))?
            .receive(stream, sender);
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
    sender
        .unbounded_send(activation)
        .map_err(io::Error::other)?;
    stream.write_all(b"ok")
}

fn forward(ready: &Path, paths: &[PathBuf], combine: bool) -> io::Result<()> {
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
    let start = Instant::now();
    let mut stream = loop {
        // The first process can still be creating its socket. Once connected,
        // never retry a submission, even if the acknowledgement is lost.
        let opened = fs::read_to_string(ready).and_then(|id| {
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other("invalid instance identity"));
            }
            connect(
                &activation_path(&id),
                timeout.saturating_sub(start.elapsed()),
            )
        });
        match opened {
            Ok(stream) => break stream,
            Err(error) if start.elapsed() >= timeout => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    };
    deadline(&stream, timeout)?;
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)?;
    let mut ack = [0; 2];
    stream.read_exact(&mut ack)?;
    if &ack != b"ok" {
        return Err(io::Error::other("activation refused"));
    }
    Ok(())
}

pub(super) struct Startup {
    phase: Arc<std::sync::OnceLock<handoff::Phase>>,
    imported: bool,
}

impl Startup {
    pub(super) fn confirm(self) {
        let _ = self.phase.set(if self.imported {
            handoff::Phase::Ready
        } else {
            handoff::Phase::Postponed
        });
    }
}

impl Instance {
    pub(super) fn startup(&self, imported: bool) -> Option<Startup> {
        Some(Startup {
            phase: self.server.as_ref()?.phase.clone(),
            imported,
        })
    }

    /// Only an installed owner also holds the predecessor's claim. Use its
    /// own profile path as the sole input to installed store selection.
    pub(crate) fn installed_profile(&self) -> Option<&Path> {
        let predecessor = self
            .predecessor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        predecessor.as_ref().and(self.ready.parent())
    }

    /// Lets the next start have the profile. Only once: afterwards these files are that start's.
    pub(crate) fn release(&self) {
        if self.is_released.swap(true, Ordering::AcqRel) {
            return;
        }
        let predecessor = self
            .predecessor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(predecessor);
        self.stopping.store(true, Ordering::Release);
        let _ = fs::remove_file(&self.ready);
        // Wakes the thread that listens, unless its queue is full: then it is awake or it hangs.
        let _ = connect(&self.endpoint, Duration::from_millis(250));
        let _ = fs::remove_file(&self.endpoint);
        let _ = fs::remove_dir(self.endpoint.parent().unwrap());
        // A fork in another thread, or a thread that hangs in a drive while the process ends, keeps the
        // file open. Release the profile here, after removing the old endpoint, even then.
        let _ = self.lock.unlock();
    }

    #[cfg(all(test, unix))]
    pub(crate) fn claim_for_test(profile: &Path) -> io::Result<Option<Self>> {
        let (sender, _) = futures::channel::mpsc::unbounded();
        Self::claim(profile, &[], false, sender)
    }

    /// Lets a child process keep the lock's file open, as a thread that hangs does.
    #[cfg(all(test, unix))]
    pub(crate) fn share_lock_for_test(&self) {
        crate::store::testing::share_with_children(&self.lock);
    }

    /// None if the running app took the files, or the user chose to quit.
    pub(super) fn claim(
        profile: &Path,
        paths: &[PathBuf],
        combine: bool,
        sender: UnboundedSender<Activation>,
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
        sender: UnboundedSender<Activation>,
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
                return forward(&ready, paths, combine)
                    .map(|()| None)
                    .map_err(|error| {
                        stderr_line!("evb-viewer-next: the open app does not answer: {error}");
                        predecessor::busy()
                    });
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        let id = fsio::random_hex(16);
        let endpoint = activation_path(&id);
        let stopping = Arc::new(AtomicBool::new(false));
        let mut owner = Self {
            predecessor: Mutex::default(),
            is_released: AtomicBool::new(false),
            lock,
            endpoint,
            ready,
            server: None,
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
            owner.predecessor = Mutex::new(claim);
        }
        let Some(listener) = listener else {
            return Ok(Some(owner));
        };
        fsio::write_atomic(&owner.ready, id.as_bytes())?;
        if cfg!(test) || crate::version::Identity::THIS_BUILD == crate::version::Identity::Stable {
            owner.server = Some(Arc::new(handoff::Server {
                owner: handoff::Peer {
                    id,
                    version: crate::version::APP_VERSION.to_owned(),
                },
                claim: owner.ready.clone(),
                phase: Arc::default(),
                admitted: Default::default(),
            }));
        }
        let server = owner.server.clone();
        thread::Builder::new()
            .name("evb-activation".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::Acquire) || sender.is_closed() {
                        break;
                    }
                    // Windows reports a process that gave up while it waited here.
                    let Ok(stream) = stream else {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    };
                    let _ = receive(stream, &sender, server.as_ref());
                }
            })?;
        Ok(Some(owner))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt, channel::mpsc, executor::block_on};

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
        let (tx, mut rx) = mpsc::unbounded();
        let first = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        let count = MAX_FILES + 5;
        let paths = (0..count)
            .flat_map(|i| std::iter::repeat_n(profile.join(format!("{i}.pdf")), 2))
            .collect();
        let input = super::super::distinct(paths);
        let (tx, _) = mpsc::unbounded();
        let forwarded = Instance::claim(&profile, &input, false, tx);
        drop(first);
        fs::remove_dir_all(profile).unwrap();
        assert!(forwarded.unwrap().is_none());
        assert_eq!(input.len(), count);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Activation::OverLimit { attempted } if attempted as usize == count
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pictures_sent_one_process_each_all_arrive_while_the_owner_starts() {
        let profile = crate::store::testing::scratch("combine-activation");
        // Nothing reads the channel yet, and the processes come many at a time.
        let (tx, mut rx) = mpsc::unbounded();
        let first = Instance::claim(&profile, &[], true, tx).unwrap().unwrap();
        let mut pictures: Vec<_> = (0..300)
            .map(|i| profile.join(format!("scan {i}.png")))
            .collect();
        for batch in pictures.chunks(50) {
            thread::scope(|scope| {
                for picture in batch {
                    let profile = &profile;
                    scope.spawn(move || {
                        let (tx, _) = mpsc::unbounded();
                        let one = std::slice::from_ref(picture);
                        assert!(Instance::claim(profile, one, true, tx).unwrap().is_none());
                    });
                }
            });
        }
        let mut received = Vec::new();
        while let Ok(Activation::Combine { combine }) = rx.try_recv() {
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
        let (tx, mut rx) = mpsc::unbounded();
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
            assert!(rx.try_recv().is_err(), "{payload}");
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
            let (tx, _) = mpsc::unbounded();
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
            predecessor: Mutex::default(),
            is_released: AtomicBool::new(false),
            lock: File::create(profile.join("native-instance.lock")).unwrap(),
            stopping: Arc::default(),
            ready: profile.join("native-instance"),
            server: None,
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
        let (tx, _rx) = mpsc::unbounded();
        let owner = Instance::claim_as(&profile, &[], false, tx, true, &|_| false).unwrap();
        assert!(owner.as_ref().unwrap().startup(true).is_none());
        assert!(!profile.join("native-usable").exists());
        let (tx, _rx) = mpsc::unbounded();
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
            let (tx, mut rx) = mpsc::unbounded();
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
            assert!(matches!(rx.try_recv(), Ok(Activation::Urls(urls)) if urls.len() == 1));
        }
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn another_invocation_transfers_one_ordered_batch_and_cannot_become_a_writer() {
        let profile = crate::store::testing::scratch("instance");
        let (tx, mut rx) = mpsc::unbounded();
        let first = Instance::claim(&profile, &[], false, tx).unwrap().unwrap();
        let input = [
            profile.join("a #1.pdf"),
            #[cfg(windows)]
            PathBuf::from(r"\\localhost\share\Мои файлы\100% #1.pdf"),
            PathBuf::new(),
            profile.join("ܫܠܡܐ.djvu"),
        ];
        let (tx, _) = mpsc::unbounded();
        assert!(
            Instance::claim(&profile, &input, false, tx)
                .unwrap()
                .is_none()
        );
        let Some(Activation::Urls(batch)) = block_on(rx.next()) else {
            panic!("activation missing")
        };
        let paths: Vec<_> = batch
            .iter()
            .map(|item| super::super::file_url(item).unwrap_or_default())
            .collect();
        assert_eq!(paths, input);
        assert!(rx.try_recv().is_err());
        drop(rx);
        // A concurrent fork holds this same open file description until exec.
        #[cfg(unix)]
        let _inherited = first.lock.try_clone().unwrap();
        drop(first);
        let (tx, _) = mpsc::unbounded();
        assert!(Instance::claim(&profile, &[], false, tx).unwrap().is_some());
        fs::remove_dir_all(profile).unwrap();
    }
}
