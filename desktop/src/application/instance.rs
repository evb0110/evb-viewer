//! The profile owns one local activation endpoint. The second process sends
//! paths, for opening or for the Combine list, or the count of a refused batch, never command-line options.
//! No network listener, periodic timer or stored document list is needed.
pub(super) mod files;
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

#[derive(Clone, Copy)]
pub(crate) enum Fence {
    Quit = 1,
    Restart = 2,
    System = 4,
}

#[derive(Clone)]
pub(super) struct Admission {
    sender: UnboundedSender<Activation>,
    closed: Arc<Mutex<u8>>,
}

impl gpui::Global for Admission {}

impl Admission {
    fn new(sender: UnboundedSender<Activation>) -> Self {
        Self {
            sender,
            closed: Arc::default(),
        }
    }

    fn send(&self, event: Activation) -> bool {
        let closed = self.closed.lock().unwrap();
        *closed == 0 && self.sender.unbounded_send(event).is_ok()
    }

    // The foreground drains the channel. A queued request wins over Quit.
    pub(super) fn seal(&self, reason: Fence) -> bool {
        let mut closed = self.closed.lock().unwrap();
        if !self.sender.is_empty() {
            return false;
        }
        *closed |= reason as u8;
        true
    }

    pub(super) fn drain(&self) -> Option<futures::channel::oneshot::Receiver<()>> {
        *self.closed.lock().unwrap() |= Fence::System as u8;
        if self.sender.is_empty() {
            return None;
        }
        let (done, ready) = futures::channel::oneshot::channel();
        let _ = self.sender.unbounded_send(Activation::Drain(done));
        Some(ready)
    }

    pub(super) fn reopen(&self, reason: Fence) {
        *self.closed.lock().unwrap() &= !(reason as u8);
    }
}

pub struct Instance {
    pub(super) admission: Admission,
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
    gate: &Admission,
    server: Option<&Arc<handoff::Server>>,
) -> io::Result<()> {
    deadline(&stream, TIMEOUT)?;
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    #[cfg(unix)]
    if &len == b"STAR" {
        return predecessor::receive(stream, gate);
    }
    if &len == b"EVB1" {
        return server
            .ok_or_else(|| fsio::invalid("not Stable"))?
            .receive(stream, &gate.sender);
    }
    if &len == b"EVB2" {
        stream.write_all(b"EVB2")?;
        stream.read_exact(&mut len)?;
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > LIMIT {
        return Err(io::Error::other("oversized activation"));
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    let activation = serde_json::from_slice(&bytes)?;
    match &activation {
        Activation::Open(files) | Activation::Combine { combine: files }
            if files.len() <= MAX_FILES => {}
        Activation::OverLimit { attempted } if *attempted as usize > MAX_FILES => {}
        _ => return Err(io::Error::other("invalid activation count")),
    }
    stream.write_all(if gate.send(activation) { b"ok" } else { b"no" })
}

enum Delivery {
    Starting,
    Refused,
    Accepted,
}

fn deliver(
    ready: &Path,
    paths: &[PathBuf],
    combine: bool,
    timeout: Duration,
) -> io::Result<Delivery> {
    let activation = if paths.len() > MAX_FILES {
        Activation::OverLimit {
            attempted: u32::try_from(paths.len()).map_err(io::Error::other)?,
        }
    } else {
        // A malformed CLI argument must not suppress valid siblings.
        let files: Vec<_> = paths.iter().filter(|p| p.is_absolute()).cloned().collect();
        if !paths.is_empty() && files.is_empty() {
            return Err(fsio::invalid("no valid activation path"));
        }
        if combine {
            Activation::Combine { combine: files }
        } else {
            Activation::Open(files)
        }
    };
    let mut bytes = serde_json::to_vec(&activation)?;
    let start = Instant::now();
    let remaining = || {
        timeout
            .checked_sub(start.elapsed())
            .filter(|t| !t.is_zero())
            .ok_or(io::ErrorKind::TimedOut)
    };
    // Before sending anything the other process may still be starting or releasing its lock.
    let Ok(id) = fs::read_to_string(ready) else {
        return Ok(Delivery::Starting);
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid instance identity"));
    }
    let endpoint = activation_path(&id);
    let Ok(mut stream) = connect(&endpoint, remaining()?) else {
        return Ok(Delivery::Starting);
    };
    deadline(&stream, remaining()?)?;
    // Old readers close on an oversized length. Only this capability probe
    // can reconnect, to the very same owner, before sending any files.
    if let Activation::Open(files) | Activation::Combine { combine: files } = &activation
        && !files.is_empty()
    {
        stream.write_all(b"EVB2")?;
        let mut reply = [0; 4];
        match stream.read_exact(&mut reply) {
            Ok(()) if &reply == b"EVB2" => {}
            Ok(()) => return Err(fsio::invalid("unknown activation protocol")),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                ) =>
            {
                bytes = files::for_old_owner(files, combine)?;
                let Ok(legacy) = connect(&endpoint, remaining()?) else {
                    return Ok(Delivery::Starting);
                };
                stream = legacy;
                deadline(&stream, remaining()?)?;
            }
            Err(e) => return Err(e),
        }
    }
    if bytes.len() > LIMIT {
        return Err(io::Error::other("activation too large"));
    }
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)?;
    let mut ack = [0; 2];
    deadline(&stream, remaining()?)?;
    stream.read_exact(&mut ack)?;
    // Once a payload has gone out, only an explicit refusal permits another attempt.
    match &ack {
        b"ok" => Ok(Delivery::Accepted),
        b"no" => Ok(Delivery::Refused),
        _ => Err(io::Error::other("unknown activation reply")),
    }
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
        let start = Instant::now();
        let timeout = if combine { COMBINE_TIMEOUT } else { TIMEOUT };
        let mut until = start + timeout;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(error)) => return Err(error),
            }
            let Some(left) = until.checked_duration_since(Instant::now()) else {
                return Err(predecessor::busy());
            };
            match deliver(&ready, paths, combine, left.min(timeout)) {
                Ok(Delivery::Accepted) => return Ok(None),
                Ok(Delivery::Refused) => until = start + COMBINE_TIMEOUT,
                Ok(Delivery::Starting) => {}
                Err(error) => {
                    stderr_line!("evb-viewer-next: the open app does not answer: {error}");
                    return Err(predecessor::busy());
                }
            }
            thread::sleep(
                Duration::from_millis(25).min(until.saturating_duration_since(Instant::now())),
            );
        }
        let id = fsio::random_hex(16);
        let endpoint = activation_path(&id);
        let stopping = Arc::new(AtomicBool::new(false));
        let mut owner = Self {
            admission: Admission::new(sender),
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
        let gate = owner.admission.clone();
        thread::Builder::new()
            .name("evb-activation".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::Acquire) || gate.sender.is_closed() {
                        break;
                    }
                    // Windows reports a process that gave up while it waited here.
                    let Ok(stream) = stream else {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    };
                    let _ = receive(stream, &gate, server.as_ref());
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
fn forward(ready: &Path, paths: &[PathBuf], combine: bool, timeout: Duration) -> io::Result<bool> {
    Ok(matches!(
        deliver(ready, paths, combine, timeout)?,
        Delivery::Accepted
    ))
}

#[cfg(test)]
pub(crate) fn socket_for_test(
    profile: &Path,
    cx: &mut gpui::App,
) -> impl Fn(&Path) -> bool + use<> {
    use futures::StreamExt;
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let owner = Instance::claim(profile, &[], false, tx).unwrap().unwrap();
    cx.set_global(owner.admission.clone());
    cx.global_mut::<super::Workspace>().presenting = false;
    cx.spawn(async move |cx| {
        while let Some(event) = rx.next().await {
            cx.update(|cx| super::handle_activation(event, cx));
        }
    })
    .detach();
    move |file| forward(&owner.ready, &[file.to_owned()], false, TIMEOUT).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt, channel::mpsc, executor::block_on};

    #[gpui::test]
    fn admitted_files_win_before_the_last_snapshot(cx: &mut gpui::TestAppContext) {
        use crate::{application, workspace::session};
        let profile = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let owner = Instance::claim(profile.path(), &[], false, tx)
            .unwrap()
            .unwrap();
        cx.update(|cx| {
            session::tests::test_session(cx);
            cx.set_global(owner.admission.clone());
            application::present_for_test(cx);
        });
        let file = profile.path().join("first.pdf");
        let send = || forward(&owner.ready, std::slice::from_ref(&file), false, TIMEOUT).unwrap();
        assert!(send());
        cx.update(session::quit);
        cx.run_until_parked();
        assert!(!cx.read(session::is_quitting));
        let Activation::Open(paths) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(paths, std::slice::from_ref(&file));
    }

    #[gpui::test]
    fn a_late_open_is_refused_until_the_reader_cancels_quit(cx: &mut gpui::TestAppContext) {
        use crate::{application, workspace::session};
        let profile = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let owner = Instance::claim(profile.path(), &[], false, tx)
            .unwrap()
            .unwrap();
        cx.update(|cx| {
            session::tests::test_session(cx);
            cx.set_global(owner.admission.clone());
            application::present_for_test(cx);
        });
        let file = profile.path().join("after.pdf");
        let send = || forward(&owner.ready, std::slice::from_ref(&file), false, TIMEOUT).unwrap();
        assert!(cx.read(|cx| application::seal_activations(Fence::Quit, cx)));
        assert!(!send());
        assert!(rx.try_recv().is_err());
        cx.update(session::cancel_quit);
        assert!(send());
        assert!(matches!(rx.try_recv(), Ok(Activation::Open(paths)) if paths == [file]));
    }

    #[test]
    fn a_definite_refusal_waits_past_the_silence_deadline() {
        let profile = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let owner = Instance::claim(profile.path(), &[], false, tx)
            .unwrap()
            .unwrap();
        assert!(owner.admission.seal(Fence::Quit));
        let file = profile.path().join("after.pdf");
        let (done, result) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                done.send(Instance::claim(
                    profile.path(),
                    std::slice::from_ref(&file),
                    false,
                    mpsc::unbounded().0,
                ))
                .unwrap()
            });
            assert!(matches!(
                result.recv_timeout(TIMEOUT + Duration::from_millis(300)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            owner.admission.reopen(Fence::Quit);
            assert!(result.recv_timeout(TIMEOUT).unwrap().unwrap().is_none());
        });
        assert!(matches!(rx.try_recv(), Ok(Activation::Open(paths)) if paths == [file]));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn two_refused_starts_reclaim_or_forward_once_after_the_snapshot() {
        let profile = tempfile::tempdir().unwrap();
        let root = profile.path();
        let lock = File::create(root.join("native-instance.lock")).unwrap();
        lock.try_lock().unwrap();
        let id = fsio::random_hex(16);
        let endpoint = activation_path(&id);
        let listener = listen(&endpoint).unwrap();
        fs::write(root.join("native-instance"), id).unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let (old, mut stale) = mpsc::unbounded();
        let gate = Admission::new(old);
        assert!(gate.seal(Fence::Quit));
        let files = [root.join("one.pdf"), root.join("two.pdf")];
        let barrier = std::sync::Barrier::new(2);
        let starts = thread::scope(|scope| {
            let starts = files.each_ref().map(|path| {
                let sender = tx.clone();
                let together = &barrier;
                scope.spawn(move || {
                    together.wait();
                    Instance::claim_as(
                        root,
                        std::slice::from_ref(path),
                        false,
                        sender,
                        false,
                        &|_| false,
                    )
                    .unwrap()
                })
            });
            // Both clients connect to the same owner before either gets an answer.
            let streams = [listener.accept().unwrap().0, listener.accept().unwrap().0];
            for stream in streams {
                receive(stream, &gate, None).unwrap();
            }
            assert!(stale.try_recv().is_err());
            fs::remove_file(root.join("native-instance")).unwrap();
            drop(listener);
            lock.unlock().unwrap();
            starts.map(|t| t.join().unwrap())
        });
        let winner = starts.iter().position(Option::is_some).unwrap();
        assert!(starts[1 - winner].is_none());
        let Activation::Open(paths) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(paths, std::slice::from_ref(&files[1 - winner]));
        assert!(rx.try_recv().is_err());
        fs::remove_dir_all(endpoint.parent().unwrap()).unwrap();
    }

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
            received.extend(combine);
        }
        drop(first);
        fs::remove_dir_all(&profile).unwrap();
        pictures.sort();
        received.sort();
        assert_eq!(received, pictures);
    }

    #[cfg(windows)]
    #[test]
    fn combine_retains_unc_and_non_unicode_names_exactly() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        let profile = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let _owner = Instance::claim(profile.path(), &[], false, tx)
            .unwrap()
            .unwrap();
        let mut unpaired = PathBuf::from(r"C:\pictures");
        unpaired.push(OsString::from_wide(&[0xd800, 46, 112, 110, 103]));
        let names = [
            PathBuf::from(r"\\localhost\share\Мои файлы\100% #1.png"),
            PathBuf::from(format!(
                r"\\?\UNC\localhost\share\{}scan.jpg",
                r"folder\".repeat(80)
            )),
            unpaired,
        ];
        assert!(
            forward(
                &profile.path().join("native-instance"),
                &names,
                true,
                COMBINE_TIMEOUT
            )
            .unwrap()
        );
        let Activation::Combine { combine } = rx.try_recv().unwrap() else {
            panic!("missing Combine")
        };
        assert_eq!(combine, names);
    }

    #[test]
    fn an_old_owner_receives_one_legacy_batch_after_declining_the_probe() {
        let profile = tempfile::tempdir().unwrap();
        let ready = profile.path().join("native-instance");
        let id = fsio::random_hex(16);
        fs::write(&ready, &id).unwrap();
        let endpoint = activation_path(&id);
        let listener = listen(&endpoint).unwrap();
        let path = profile.path().join("100% #1 ܫ.png");
        let expected = path.clone();
        let owner = thread::spawn(move || {
            for combine in [false, true] {
                let mut len = [0; 4];
                let (mut probe, _) = listener.accept().unwrap();
                deadline(&probe, TIMEOUT).unwrap();
                probe.read_exact(&mut len).unwrap();
                assert!(u32::from_le_bytes(len) as usize > LIMIT);
                drop(probe);
                let (mut stream, _) = listener.accept().unwrap();
                deadline(&stream, TIMEOUT).unwrap();
                stream.read_exact(&mut len).unwrap();
                let mut bytes = vec![0; u32::from_le_bytes(len) as usize];
                stream.read_exact(&mut bytes).unwrap();
                let message: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let urls = if combine {
                    &message["combine"]
                } else {
                    &message
                };
                assert_eq!(urls.as_array().unwrap().len(), 1);
                assert_eq!(
                    super::super::file_url(urls[0].as_str().unwrap()).unwrap(),
                    expected
                );
                stream.write_all(b"ok").unwrap();
            }
        });
        for combine in [false, true] {
            assert!(forward(&ready, std::slice::from_ref(&path), combine, TIMEOUT).unwrap());
        }
        owner.join().unwrap();
        fs::remove_dir_all(endpoint.parent().unwrap()).unwrap();
    }

    #[test]
    fn malformed_activations_are_never_delivered_or_acknowledged() {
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
            serde_json::json!([""]),
            serde_json::json!({"combine": ["https://example.com/a.png"]}),
            serde_json::json!([std::ffi::OsString::from("relative.pdf")]),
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
            admission: Admission::new(mpsc::unbounded().0),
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
            assert!(matches!(rx.try_recv(), Ok(Activation::Open(paths)) if paths.len() == 1));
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
        let Some(Activation::Open(batch)) = block_on(rx.next()) else {
            panic!("activation missing")
        };
        assert_eq!(
            batch,
            input
                .into_iter()
                .filter(|p| !p.as_os_str().is_empty())
                .collect::<Vec<_>>()
        );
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
