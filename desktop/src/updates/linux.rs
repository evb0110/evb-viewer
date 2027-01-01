//! The app's half of the Linux handoff. `evb_updater::linux` describes the
//! other two processes and what passes between them.
use super::*;
use evb_updater::Identity;
use evb_updater::linux::{
    self, COMMIT, HANDOFF_LOCK_FILE, HANDOFF_SCHEMA, HELPER_EXECUTABLE, NoPublisher, Request, Work,
    read_line,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const INCOMPLETE: &str = "dpkg has not finished with the package";
const PKEXEC: &str = "/usr/bin/pkexec";
const POLL: Duration = Duration::from_millis(100);
/// Much longer than the waiter waits, and than dpkg needs for any one step.
/// Only for work of which nothing is known.
const STALLED: Duration = Duration::from_secs(60 * 60);
/// Both processes only have to pass a word on.
const CONFIRMATION: Duration = Duration::from_secs(5);

pub(super) struct Linux {
    pub(super) dir: PathBuf,
    /// Whether this binary came from our installed Debian package, even when
    /// polkit or systemd is unavailable for automatic handoff.
    pub(super) packaged: bool,
    /// `None` when this copy did not come from our package, or the system has
    /// no polkit or no systemd. New versions are then installed by hand.
    pub(super) handoff: Option<Handoff>,
    /// Whether the system replaces the package now.
    pub(super) work: fn() -> Work,
    /// Whether dpkg has finished with the package, if that can be told.
    pub(super) complete: fn() -> Option<bool>,
    /// The directory where dpkg records every step of its work.
    pub(super) steps: PathBuf,
}

/// The two command lines of one install.
pub(super) struct Handoff {
    pub(super) install: Vec<OsString>,
    pub(super) relaunch: Vec<OsString>,
    pub(super) notices: Notices,
}

pub(super) fn for_this_process(notices: Notices) -> Result<Arc<dyn Installer>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = dirs::cache_dir()
        .ok_or("missing user cache directory")?
        .join(staging_name());
    let is_packaged = from_package(Identity::THIS_BUILD, &exe, Path::new("/"));
    let handoff = packaged(Identity::THIS_BUILD, &exe, Path::new("/")).then(|| {
        // Use the `/opt/...` path so polkit's `exec.path` matches even when
        // `/opt` is a symlink to another volume.
        let helper = packaged_helper(Identity::THIS_BUILD).into_os_string();
        Handoff {
            install: vec![
                PKEXEC.into(),
                // Without a desktop agent it would ask in a terminal nobody sees.
                "--disable-internal-agent".into(),
                helper.clone(),
                "--install".into(),
            ],
            relaunch: vec![helper, "--relaunch".into(), dir.clone().into()],
            notices,
        }
    });
    Ok(Arc::new(Linux {
        dir,
        packaged: is_packaged,
        handoff,
        work: || linux::work(Identity::THIS_BUILD.package_name()),
        complete: || linux::complete(Identity::THIS_BUILD.package_name()),
        steps: "/var/lib/dpkg/updates".into(),
    }))
}

pub(super) fn packaged_helper(identity: Identity) -> PathBuf {
    PathBuf::from(format!(
        "/opt/{}/{HELPER_EXECUTABLE}",
        identity.product_name()
    ))
}

/// Follow a linked /opt, comparing the installation directory as well as
/// the regular files in it.
fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(first), Ok(second)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    first.dev() == second.dev() && first.ino() == second.ino()
}

/// Whether `exe` is the binary our Debian package installed.
pub(super) fn from_package(identity: Identity, exe: &Path, root: &Path) -> bool {
    let package = identity.package_name();
    let path = format!("/opt/{}/{package}", identity.product_name());
    let at = |path: &str| root.join(path.trim_start_matches('/'));
    let installed = at(&path);
    // The package manager replaces the entry in this directory. Hard links
    // elsewhere would continue to run the old version after replacement.
    exe.file_name() == installed.file_name()
        && exe.is_file()
        && exe
            .parent()
            .zip(installed.parent())
            .is_some_and(|(a, b)| same_file(a, b))
        && same_file(exe, &installed)
        && fs::read_to_string(at(&format!("/var/lib/dpkg/info/{package}.list")))
            .is_ok_and(|files| files.lines().any(|file| file == path))
}

/// Whether `exe` is the file our package installed, with all it needs to ask
/// for the password and to know when apt is done. An unpacked or copied app is
/// not: root would replace another installation than the one that runs.
pub(super) fn packaged(identity: Identity, exe: &Path, root: &Path) -> bool {
    let helper = format!("/opt/{}/{HELPER_EXECUTABLE}", identity.product_name());
    let at = |path: &str| root.join(path.trim_start_matches('/'));
    from_package(identity, exe, root)
        && at(&helper).is_file()
        && same_file(&exe.with_file_name(HELPER_EXECUTABLE), &at(&helper))
        && at(&format!(
            "/usr/share/polkit-1/actions/{}.update.policy",
            identity.bundle_id()
        ))
        .is_file()
        && at(PKEXEC).is_file()
        && at("/run/systemd/system").is_dir()
}

/// polkit starts the helper without the session's environment.
fn proxy() -> Option<String> {
    [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// In its own process group, so that nothing sent to the app's reaches it.
fn command(line: &[OsString]) -> Command {
    let mut command = Command::new(&line[0]);
    command.args(&line[1..]).process_group(0);
    command
}

/// A process that ends with its owner. For pkexec that takes the password dialog
/// away. The helper of root, which takes its place after the password, cannot be
/// killed: it ends when its input does, which is why [`send`] lets go of that.
struct Started(Option<Child>);

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            crate::bounded_command::stop(child);
        }
    }
}

impl Started {
    /// Why pkexec ended without starting the helper.
    fn refusal(mut self) -> Blocked {
        let Some(child) = self.0.as_mut() else {
            return "the installer is gone".into();
        };
        let deadline = Instant::now() + CONFIRMATION;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                _ => return "the installer stopped answering".into(),
            }
        };
        let said = child.stderr.take().map(written).unwrap_or_default();
        let reason = format!("pkexec ended with {code:?}: {}", said.trim());
        match code {
            Some(126) => Blocked::new(Problem::NotAuthorized, reason),
            Some(127) if said.contains("No authentication agent") => {
                Blocked::new(Problem::NoPasswordDialog, reason)
            }
            Some(127) if said.contains("Not authorized") => {
                Blocked::new(Problem::NotAuthorized, reason)
            }
            _ => Blocked::from(reason),
        }
    }
}

/// What a process that has ended wrote. One that it left behind may hold the
/// pipe for ever, so this takes only what is there.
fn written(mut pipe: ChildStderr) -> String {
    let mut said = [0; 4096];
    let mut length = 0;
    if unblock(&pipe).is_ok() {
        while let Ok(more @ 1..) = pipe.read(&mut said[length..]) {
            length += more;
        }
    }
    String::from_utf8_lossy(&said[..length]).into_owned()
}

/// Reads and writes on this end of a pipe no longer wait for the other one.
fn unblock(pipe: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: the descriptor is open while its owner is borrowed.
    match unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Sends everything and hands the pipe back for the commit. A Cancel closes it
/// even while nobody reads, and so tells the installer.
pub(super) fn send(
    mut pipe: ChildStdin,
    mut content: io::Take<impl Read>,
    cancelled: impl Fn() -> bool,
) -> io::Result<ChildStdin> {
    unblock(&pipe)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let length = match content.read(&mut buffer) {
            Ok(0) if content.limit() == 0 => return Ok(pipe),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            length => length?,
        };
        let mut rest = &buffer[..length];
        while !rest.is_empty() {
            if cancelled() {
                return Err(io::Error::other("the install was cancelled"));
            }
            match pipe.write(rest) {
                Ok(written) => rest = &rest[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => room(&pipe),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Returns when the pipe takes more, or after a moment.
fn room(pipe: &ChildStdin) {
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid descriptor, borrowed for the call.
    unsafe { libc::poll(&mut fd, 1, POLL.as_millis() as libc::c_int) };
}

/// The first line of a process and the rest of its output.
fn first_line<R: Read + Send + 'static>(
    mut output: R,
    cancelled: &dyn Fn() -> bool,
) -> Result<(io::Result<Vec<u8>>, R), Blocked> {
    let (answered, answer) = mpsc::channel();
    crate::worker::builder("evb-install-reply")
        .spawn(move || {
            let line = read_line(&mut output);
            let _ = answered.send((line, output));
        })
        .map_err(|error| error.to_string())?;
    loop {
        match answer.recv_timeout(POLL) {
            Ok(answer) => return Ok(answer),
            Err(RecvTimeoutError::Timeout) if !cancelled() => {}
            Err(_) => return Err("the install was cancelled".into()),
        }
    }
}

fn expect_ready(line: &[u8]) -> Result<(), Blocked> {
    match serde_json::from_slice::<Reply>(line).map_err(|e| e.to_string())? {
        Reply::Ready => Ok(()),
        Reply::Refused { problem, detail } => Err(Blocked::new(problem, detail)),
        Reply::Committed | Reply::Installed => Err("the installer did not wait".into()),
    }
}

/// Both processes have said that they are ready. Dropped without a commit, it
/// ends the waiter first, before that sees the installer end and opens the app.
struct Prepared {
    waiter: Started,
    /// Where the waiter confirms the commit.
    confirmation: ChildStdout,
    /// Held by the waiter.
    lock: PathBuf,
    installing: Started,
    stdin: ChildStdin,
    _stage: VerifiedStage,
}

impl Prepared {
    fn commit(self) -> Result<(), String> {
        let Self {
            mut waiter,
            confirmation,
            lock,
            mut installing,
            mut stdin,
            _stage,
        } = self;
        if let Err(reason) = confirm(&mut waiter, confirmation, &lock, &mut stdin) {
            // It must not open a second app when the installer ends.
            drop(waiter);
            // The end of the pipe alone would start a committed install.
            let _ = stdin.write_all(b"\n");
            return Err(reason);
        }
        waiter.0.take();
        installing.0.take();
        // The installer starts when this process, and with it the pipe, ends.
        std::mem::forget(stdin);
        Ok(())
    }
}

/// Commits, and returns once the installer has the word and the waiter, which
/// reads the installer's answers, has passed that on.
fn confirm(
    waiter: &mut Started,
    confirmation: ChildStdout,
    lock: &Path,
    stdin: &mut ChildStdin,
) -> Result<(), String> {
    let waits = matches!(waiter.0.as_mut().map(Child::try_wait), Some(Ok(None)));
    if !waits || !super::lock_held(lock) {
        return Err("the restart helper is gone".into());
    }
    stdin.write_all(COMMIT).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + CONFIRMATION;
    let line = match first_line(confirmation, &|| Instant::now() >= deadline) {
        Ok((Ok(line), _)) => line,
        _ => return Err("the restart helper did not confirm the install".into()),
    };
    match serde_json::from_slice(&line) {
        Ok(Reply::Committed) => Ok(()),
        _ => Err("the restart helper did not confirm the install".into()),
    }
}

impl Linux {
    /// A manual apt or dpkg transaction has no handoff. The database locks
    /// persist between transactions and may be readable only by root. Match
    /// their device and inode against the kernel's list of held locks.
    fn package_manager_idle(&self) -> io::Result<bool> {
        let locks = fs::read_to_string("/proc/locks")?;
        for name in ["lock", "lock-frontend"] {
            let file = match fs::metadata(self.steps.with_file_name(name)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let id = format!(
                "{:02x}:{:02x}:{}",
                libc::major(file.dev()),
                libc::minor(file.dev()),
                file.ino()
            );
            if locks
                .lines()
                .any(|line| line.split_ascii_whitespace().nth(5) == Some(id.as_str()))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether neither the waiter nor dpkg has done anything for a long time.
    /// Also after a change of the clock, which can make a time lie ahead.
    fn stalled(&self) -> bool {
        let step = fs::metadata(&self.steps).and_then(|found| found.modified());
        [linux::traces(&self.dir), step.ok()]
            .into_iter()
            .flatten()
            .all(|at| at.elapsed().unwrap_or_else(|ahead| ahead.duration()) > STALLED)
    }
}

impl Installer for Linux {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &NoPublisher
    }

    fn obstacle(&self, _: &ReleaseTag) -> Option<Blocked> {
        self.handoff.is_none().then(|| {
            Blocked::new(
                Problem::ByHand,
                "this copy did not come from our package, or polkit or systemd is missing",
            )
        })
    }

    fn running(&self) -> bool {
        super::lock_held(&self.dir.join(HANDOFF_LOCK_FILE))
    }

    /// Nobody may start into a package that is being replaced, whoever asked for
    /// that and however long it takes. A restart of the computer ends it. Where
    /// that is not known, only the user whose update it was waits, and not for
    /// ever: [`Self::recover`] then says that it has not ended.
    fn still_installing(&self) -> bool {
        let handed_over = match (self.work)() {
            Work::Running => return true,
            Work::Ended => self.running(),
            Work::Unknown => self.running() || linux::traces(&self.dir).is_some(),
        };
        handed_over && !self.stalled()
    }

    fn read(&self, running: &ReleaseTag) -> Result<Settled, String> {
        let waits = self.running();
        let traces = linux::traces(&self.dir).is_some();
        let refused = |problem, detail: &str| Reply::Refused {
            problem,
            detail: detail.into(),
        };
        let incomplete = || refused(Problem::Incomplete, INCOMPLETE);
        if !waits && !traces {
            if self.packaged
                && (self.complete)() == Some(false)
                && matches!(self.package_manager_idle(), Ok(true))
            {
                return Ok(Settled::kept(
                    PreviousHandoff::Linux(incomplete()),
                    Some(running.clone()),
                ));
            }
            return Ok(Settled::default());
        }
        let unended = waits || (self.work)() != Work::Ended;
        if !waits {
            linux::remove_partial(&self.dir);
        }
        let result = linux::read_result(&self.dir).map_err(|e| e.to_string())?;
        let told = result.is_some();
        let (reply, tag) = result.map_or((None, None), |(reply, tag)| (Some(reply), tag));
        // That this version runs is not enough: dpkg puts the app in place long
        // before it has finished with the package.
        let reply = if unended {
            refused(
                Problem::RestartComputer,
                "the last installation has not ended",
            )
        } else {
            match ((self.complete)(), reply) {
                (Some(false), _) => incomplete(),
                // It is in place whatever answer got lost, or a newer one came
                // another way since.
                (Some(true), Some(_)) if tag.as_ref().is_some_and(|tag| tag <= running) => {
                    Reply::Installed
                }
                (_, Some(reply)) => reply,
                (_, None) => return Ok(Settled::default()),
            }
        };
        // Without a word on it, nothing may still count this version as installed.
        let previous = PreviousHandoff::Linux(reply);
        let doubted = matches!(
            previous.problem(),
            Some(Problem::RestartComputer | Problem::Incomplete)
        );
        Ok(Settled {
            previous: Some(previous),
            attempted: tag.or_else(|| doubted.then(|| running.clone())),
            told,
        })
    }

    fn acknowledge(&self) -> Result<(), String> {
        fs::remove_file(self.dir.join(linux::RESULT_FILE)).map_err(|e| e.to_string())
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        _: &PublisherPolicy,
        attempt: &Attempt,
    ) -> Result<Release, Blocked> {
        let failed = |e: io::Error| Blocked::from(e.to_string());
        let handoff = self
            .handoff
            .as_ref()
            .ok_or("this copy is updated by hand")?;
        let deb = File::open(stage.artifact_path()).map_err(failed)?;
        let size = deb.metadata().map_err(failed)?.len();
        let mut line = serde_json::to_vec(&Request {
            schema: HANDOFF_SCHEMA,
            tag: stage.tag().to_string(),
            native_nightly: request.handoff_nightly(),
            cohort: request.cohort.map(str::to_owned),
            proxy: proxy(),
            size,
        })
        .map_err(|e| e.to_string())?;
        line.push(b'\n');

        let mut child = command(&handoff.install)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("the installer has no pipes".into());
        };
        let installing = Started(Some(child));
        // Nobody reads the bytes before the password is right. A refusal ends
        // the pipe, and the answer below says why.
        let sender = attempt.clone();
        let sent = crate::worker::builder("evb-install-send")
            .spawn(move || {
                let total = line.len() as u64 + size;
                let content = io::Cursor::new(line).chain(deb).take(total);
                send(stdin, content, || sender.cancelled())
            })
            .map_err(failed)?;
        let (line, stdout) = first_line(stdout, &|| attempt.cancelled())?;
        let Ok(line) = line else {
            return Err(installing.refusal());
        };
        expect_ready(&line)?;
        let stdin = sent
            .join()
            .map_err(|_| "sending the update failed")?
            .map_err(failed)?;

        // It reads the installer's last answer in this app's place. Without it
        // nothing would open the app again, so it has to be ready first.
        let mut child = command(&handoff.relaunch)
            .arg(stage.tag().to_string())
            .arg(&handoff.notices.still_installing)
            .arg(&handoff.notices.incomplete)
            .stdin(Stdio::from(stdout))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let output = child.stdout.take();
        let waiter = Started(Some(child));
        let output = output.ok_or("the restart helper has no pipe")?;
        let (line, confirmation) = first_line(output, &|| attempt.cancelled())?;
        let line = line.map_err(|_| "the restart helper ended without an answer")?;
        expect_ready(&line)?;

        let prepared = Prepared {
            waiter,
            confirmation,
            lock: self.dir.join(HANDOFF_LOCK_FILE),
            installing,
            stdin,
            _stage: stage,
        };
        Ok(Box::new(move || Ok(prepared.commit()?)))
    }
}
