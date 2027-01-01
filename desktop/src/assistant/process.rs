//! A provider CLI child and everything it starts. Dropping the handle kills
//! the whole tree: its own process group on Unix, a Job Object through
//! `evb-windows-job-launcher` on Windows, as the engine runs. If this process
//! dies instead, the Windows job closes with its last handle, and on every
//! system the child's stdin reaches end of file, which ends each supported
//! CLI's stdio mode. (`PR_SET_PDEATHSIG` is not used: Linux sends it when the
//! spawning thread exits, and providers start on short-lived workers.) Output lines are bounded; stderr keeps only a short tail for
//! diagnostics.
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub const MAX_LINE: usize = super::limits::MAX_PROVIDER_LINE;
const STDERR_TAIL: usize = 4096;
/// What is kept of the output of a command that `finish` waits for.
const MAX_OUTPUT: usize = 256 * 1024;

pub enum Line {
    Text(String),
    /// A line over `MAX_LINE`: the stream is no longer trusted.
    Oversized,
    Closed,
}

pub(super) fn receive_before(
    lines: &mpsc::Receiver<Line>,
    deadline: Instant,
) -> Result<Line, mpsc::RecvTimeoutError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(mpsc::RecvTimeoutError::Timeout);
    }
    lines.recv_timeout(remaining)
}

#[test]
fn expired_deadline_does_not_read_queued_output() {
    let (sender, lines) = mpsc::channel();
    sender.send(Line::Text("still working".into())).unwrap();
    assert!(matches!(
        receive_before(&lines, Instant::now()),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

pub struct Spec<'a> {
    pub(crate) diagnostics: super::Diagnostics,
    pub program: &'a Path,
    pub args: Vec<OsString>,
    /// The complete environment; nothing else is inherited.
    pub env: Vec<(OsString, OsString)>,
    pub cwd: &'a Path,
    /// The run this child belongs to, if its owner may end it from outside.
    pub within: Option<&'a Children>,
}

/// The children of runs that end with their owner, such as a catalog check.
/// Whoever drives a child still waits for it; `end` only kills.
#[derive(Clone, Default)]
pub struct Children(Arc<Roster>);

#[derive(Default)]
struct Roster {
    ended: AtomicBool,
    /// Held for moments only, never while a child starts: the window thread takes it.
    trees: Mutex<Vec<Weak<Tree>>>,
}

impl Children {
    /// Kills every running tree without waiting and refuses later children. One that is starting now
    /// is ended by the thread that starts it (`spawn_with`).
    pub fn end(&self) {
        self.0.ended.store(true, Ordering::SeqCst);
        let trees = std::mem::take(&mut *self.0.trees.lock().unwrap());
        for tree in trees.into_iter().filter_map(|tree| tree.upgrade()) {
            tree.kill();
        }
    }

    pub fn ended(&self) -> bool {
        self.0.ended.load(Ordering::SeqCst)
    }

    fn add(&self, tree: &Arc<Tree>) {
        let mut trees = self.0.trees.lock().unwrap();
        trees.retain(|tree| tree.strong_count() > 0);
        trees.push(Arc::downgrade(tree));
    }
}

/// What ends a child and everything it started, from any thread: its process
/// group on Unix, the launcher's control pipe on Windows. `None` once reaped.
struct Tree(Mutex<Option<Root>>);
#[cfg(unix)]
type Root = libc::pid_t;
#[cfg(windows)]
type Root = std::fs::File;

impl Tree {
    /// Asks for the end of the tree; never waits for it.
    fn kill(&self) {
        #[cfg_attr(unix, allow(unused_mut))]
        let mut root = self.0.lock().unwrap();
        #[cfg(unix)]
        if let Some(group) = *root {
            // SAFETY: the child leads its own group; this reaches what it started.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(mut job) = root.take() {
            // The end of the pipe says the same to a launcher that has not opened it yet.
            let _ = job.write_all(b"q");
        }
    }
}

pub struct Provider {
    child: Child,
    stdin: Option<ChildStdin>,
    tree: Arc<Tree>,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    stderr_reader: thread::JoinHandle<()>,
}

/// A command that ended by itself.
pub struct Finished {
    pub ok: bool,
    pub stdout: String,
    /// As `Provider::diagnostic`.
    pub stderr: String,
}

impl Provider {
    pub fn spawn(spec: Spec, lines: mpsc::Sender<Line>) -> io::Result<Self> {
        Self::spawn_with(spec, lines, Command::spawn)
    }

    /// `start` can take as long as the program's drive takes to answer.
    fn spawn_with(
        spec: Spec,
        lines: mpsc::Sender<Line>,
        start: impl FnOnce(&mut Command) -> io::Result<Child>,
    ) -> io::Result<Self> {
        let closing = || io::Error::other("the assistant is closing");
        if spec.within.is_some_and(Children::ended) {
            return Err(closing());
        }
        let (mut command, _job) = command(spec.program, &spec.args)?;
        command
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .current_dir(spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = start(&mut command)?;
        #[cfg(unix)]
        let root = Some(child.id() as libc::pid_t);
        #[cfg(windows)]
        let root = _job;
        let tree = Arc::new(Tree(Mutex::new(root)));
        if let Some(children) = spec.within {
            children.add(&tree);
            // `end` came while the child started. Listed first, checked then: one of the two sees it.
            if children.ended() {
                tree.kill();
                let _ = child.kill();
                let _ = child.wait();
                *tree.0.lock().unwrap() = None;
                return Err(closing());
            }
        }
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        thread::Builder::new()
            .name("evb-provider-out".into())
            .spawn(move || read_lines(stdout, lines))?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let sink = tail.clone();
        let stderr_reader = thread::Builder::new()
            .name("evb-provider-err".into())
            .spawn(move || {
                // Never cut through an unfiltered value. Drain oversized lines
                // without retaining a suffix that might be part of a secret.
                let mut reader = BufReader::new(stderr);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match reader
                        .by_ref()
                        .take(STDERR_TAIL as u64 + 1)
                        .read_until(b'\n', &mut line)
                    {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let clean = if line.len() > STDERR_TAIL {
                        if !line.ends_with(b"\n") && reader.skip_until(b'\n').is_err() {
                            break;
                        }
                        String::new()
                    } else {
                        spec.diagnostics.filter(&String::from_utf8_lossy(&line))
                    };
                    let mut tail = sink.lock().unwrap();
                    tail.extend(if clean.is_empty() {
                        b"[redacted]".as_slice()
                    } else {
                        clean.as_bytes()
                    });
                    tail.push_back(b'\n');
                    let excess = tail.len().saturating_sub(STDERR_TAIL);
                    tail.drain(..excess);
                }
            })?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            tree,
            stderr: tail,
            stderr_reader,
        })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "provider stdin closed"))?;
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The end of stderr, with anything shaped like a token removed.
    pub fn diagnostic(&self) -> String {
        let tail = self.stderr.lock().unwrap();
        let text = String::from_utf8_lossy(&tail.iter().copied().collect::<Vec<_>>()).into_owned();
        super::sanitize(&text)
    }

    /// Waits for a command that ends by itself. `None`: not before `deadline`. Nothing it started is
    /// left either way, so its output ends and the readers do too.
    pub fn finish(mut self, lines: &mpsc::Receiver<Line>, deadline: Instant) -> Option<Finished> {
        const STEP: Duration = Duration::from_millis(20);
        self.stdin = None;
        let mut stdout = String::new();
        let mut open = true;
        let mut take = |line| match line {
            Line::Text(line) => {
                if stdout.len() + line.len() < MAX_OUTPUT {
                    stdout.push_str(&line);
                    stdout.push('\n');
                }
                true
            }
            Line::Oversized | Line::Closed => false,
        };
        let status = loop {
            if let Some(status) = self.exited() {
                break status;
            }
            if Instant::now() >= deadline {
                return None;
            }
            if !open {
                thread::sleep(STEP);
            } else if let Ok(line) = lines.recv_timeout(STEP) {
                open = take(line);
            }
        };
        // What the command left running would keep both pipes open.
        self.tree.kill();
        while open {
            open = take(receive_before(lines, deadline).ok()?);
        }
        while !self.stderr_reader.is_finished() {
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
        Some(Finished {
            ok: status.success(),
            stdout,
            stderr: self.diagnostic(),
        })
    }

    /// Closes stdin, gives the CLI `grace` to exit, then kills the tree.
    pub fn stop(&mut self, grace: Duration) {
        self.stdin = None;
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if self.exited().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.kill_tree();
    }

    fn kill_tree(&mut self) {
        self.tree.kill();
        #[cfg(windows)]
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && self.exited().is_none() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        *self.tree.0.lock().unwrap() = None;
    }
}

/// One bounded JSON message from a live provider, or the reason its stream ended.
pub fn message(
    lines: &mpsc::Receiver<Line>,
    provider: &Weak<Mutex<Provider>>,
    name: &str,
) -> Result<serde_json::Value, String> {
    match lines.recv() {
        Ok(Line::Text(line)) => {
            serde_json::from_str(&line).map_err(|_| format!("{name} sent malformed output."))
        }
        Ok(Line::Oversized) => Err(format!("{name} sent an oversized message.")),
        Ok(Line::Closed) | Err(_) => {
            let detail = last_words(provider);
            Err(if detail.is_empty() {
                format!("{name} exited.")
            } else {
                format!("{name} exited: {detail}")
            })
        }
    }
}

/// `Provider::diagnostic` once stdout has closed. The other pipe can still hold the reason then, so
/// this waits for its end, but not long: something the CLI started can keep it open.
pub fn last_words(provider: &Weak<Mutex<Provider>>) -> String {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let Some(provider) = provider.upgrade() else {
            return String::new();
        };
        let provider = provider.lock().unwrap();
        if provider.stderr_reader.is_finished() || Instant::now() >= deadline {
            return provider.diagnostic();
        }
        drop(provider);
        thread::sleep(Duration::from_millis(5));
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.stdin = None;
        self.kill_tree();
    }
}

fn read_lines(stdout: impl Read, lines: mpsc::Sender<Line>) {
    let mut reader = BufReader::with_capacity(1 << 16, stdout);
    loop {
        let mut line = Vec::new();
        match reader
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > MAX_LINE => {
                let _ = lines.send(Line::Oversized);
                break;
            }
            Ok(_) => {
                while matches!(line.last(), Some(b'\n' | b'\r')) {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                if lines
                    .send(Line::Text(String::from_utf8_lossy(&line).into_owned()))
                    .is_err()
                {
                    return;
                }
            }
        }
    }
    let _ = lines.send(Line::Closed);
}

#[cfg(unix)]
fn command(program: &Path, args: &[OsString]) -> io::Result<(Command, Option<()>)> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(program);
    command.args(args).process_group(0);
    Ok((command, None))
}

#[cfg(windows)]
fn command(program: &Path, args: &[OsString]) -> io::Result<(Command, Option<std::fs::File>)> {
    let launcher = std::env::current_exe()?.with_file_name("evb-windows-job-launcher.exe");
    let (command, control) = crate::windows_job::command(&launcher, program, args, "-provider")?;
    Ok((command, Some(control)))
}

#[cfg(all(test, windows))]
#[test]
fn provider_job_launcher_retains_its_path_and_arguments() {
    let program = Path::new(r"C:\synthetic\provider.exe");
    let args = [OsString::from("serve"), OsString::from("two words")];
    let (command, control) = command(program, &args).unwrap();
    assert!(control.is_some());
    assert_eq!(
        command.get_program(),
        std::env::current_exe()
            .unwrap()
            .with_file_name("evb-windows-job-launcher.exe")
            .as_os_str(),
    );
    let argv = command.get_args().collect::<Vec<_>>();
    assert!(
        argv[0]
            .to_string_lossy()
            .starts_with(r"\\.\pipe\evb-viewer-next-provider-")
    );
    assert_eq!(argv[1], "1");
    let sep = argv.iter().position(|arg| *arg == "--").unwrap();
    let flags = &argv[2..sep];
    assert!(
        !flags.iter().any(|arg| *arg == "--memory-limit-bytes"),
        "assistant helper must not be commit-killed on transient dips: {argv:?}"
    );
    assert!(
        !flags.iter().any(|arg| *arg == "--below-normal-priority"),
        "interactive assistant helper must stay at normal priority: {argv:?}"
    );
    assert_eq!(argv[sep + 1], program.as_os_str());
    assert_eq!(argv[sep + 2], args[0].as_os_str());
    assert_eq!(argv[sep + 3], args[1].as_os_str());
}

#[cfg(all(test, unix))]
#[test]
fn provider_command_keeps_normal_priority() {
    let parent_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let (mut cmd, _) = command(Path::new("/bin/sleep"), &[OsString::from("5")]).unwrap();
    let mut child = cmd.spawn().expect("spawn sleep");
    let child_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, child.id() as libc::id_t) };
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        child_nice, parent_nice,
        "assistant provider must run at normal priority ({parent_nice}), got {child_nice}"
    );
}

/// Needs the job launcher beside the test program on Windows, so
/// `scripts/ci/run-desktop-engine-tests.mjs` runs it there.
#[cfg(test)]
mod tree_process_tests {
    use super::*;

    #[cfg(unix)]
    fn alive(pid: &str) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 }
    }

    #[cfg(windows)]
    fn alive(pid: &str) -> bool {
        let listed = std::process::Command::new("tasklist")
            .args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")])
            .output()
            .unwrap();
        assert!(listed.status.success());
        String::from_utf8_lossy(&listed.stdout).contains(&format!("\"{pid}\""))
    }

    /// What a provider starts for its own tools ends with it, and the pipes close.
    #[test]
    #[cfg_attr(
        windows,
        ignore = "requires evb-windows-job-launcher beside the test executable"
    )]
    fn ending_a_run_ends_what_its_child_started_too() {
        #[cfg(unix)]
        let (program, args) = ("/bin/sh", ["-c", "sleep 300 & echo $!; wait"].as_slice());
        #[cfg(windows)]
        let (program, args) = (
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$p = Start-Process ping.exe -ArgumentList '-n','300','127.0.0.1' -PassThru -WindowStyle Hidden; [Console]::Out.WriteLine($p.Id); $p.WaitForExit()",
            ]
            .as_slice(),
        );
        let (send, lines) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let children = Children::default();
        let mut provider = Provider::spawn(
            Spec {
                diagnostics: Default::default(),
                program: Path::new(program),
                args: args.iter().map(Into::into).collect(),
                env: std::env::vars_os().collect(),
                cwd: dir.path(),
                within: Some(&children),
            },
            send,
        )
        .unwrap();
        let Line::Text(grandchild) = lines.recv_timeout(Duration::from_secs(60)).unwrap() else {
            panic!("no process id: {}", provider.diagnostic());
        };
        let grandchild = grandchild.trim();
        assert!(alive(grandchild));
        children.end();
        let deadline = Instant::now() + Duration::from_secs(20);
        // Seen gone once is enough: Windows soon gives the number to another process.
        while provider.exited().is_none() || alive(grandchild) {
            assert!(
                Instant::now() < deadline,
                "the child or what it started outlived the run"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(
            lines.recv_timeout(Duration::from_secs(20)),
            Ok(Line::Closed)
        ));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn sleeper(dir: &Path, within: Option<&Children>) -> io::Result<Provider> {
        Provider::spawn(
            Spec {
                diagnostics: Default::default(),
                program: Path::new("/bin/sleep"),
                args: vec!["300".into()],
                env: Vec::new(),
                cwd: dir,
                within,
            },
            mpsc::channel().0,
        )
    }

    #[test]
    fn ending_a_run_kills_only_its_children_and_refuses_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let children = Children::default();
        let mut inside = sleeper(dir.path(), Some(&children)).unwrap();
        let mut outside = sleeper(dir.path(), None).unwrap();
        children.end();
        let deadline = Instant::now() + Duration::from_secs(5);
        while inside.exited().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(inside.exited().is_some());
        assert!(outside.exited().is_none());
        assert!(sleeper(dir.path(), Some(&children)).is_err());
    }

    /// A program on a drive that does not answer blocks its start. `end` does not wait for that, and
    /// the child that comes late is ended by the thread that started it.
    #[test]
    fn ending_a_run_does_not_wait_for_a_start_that_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let children = Children::default();
        let (blocked, starting) = mpsc::channel();
        let (answer, answered) = mpsc::channel::<()>();
        let (pid, started) = mpsc::channel();
        let starter = thread::spawn({
            let (dir, children) = (dir.path().to_owned(), children.clone());
            move || {
                let spec = Spec {
                    diagnostics: Default::default(),
                    program: Path::new("/bin/sleep"),
                    args: vec!["300".into()],
                    env: Vec::new(),
                    cwd: &dir,
                    within: Some(&children),
                };
                Provider::spawn_with(spec, mpsc::channel().0, |command| {
                    blocked.send(()).unwrap();
                    answered.recv().unwrap();
                    let child = command.spawn()?;
                    pid.send(child.id() as i32).unwrap();
                    Ok(child)
                })
                .is_err()
            }
        });
        starting.recv().unwrap();
        let (ended_tx, ended_rx) = mpsc::channel();
        let ender = thread::spawn({
            let children = children.clone();
            move || {
                children.end();
                let _ = ended_tx.send(());
            }
        });
        if ended_rx.recv_timeout(Duration::from_secs(30)).is_err() {
            let _ = answer.send(());
            let _ = ender.join();
            let _ = starter.join();
            panic!("children.end() waited for a blocked spawn");
        }
        ender.join().unwrap();
        assert!(!starter.is_finished());

        answer.send(()).unwrap();
        assert!(starter.join().unwrap(), "a late child was handed out");
        assert!(!alive(started.recv().unwrap()), "a late child survived");
    }

    #[test]
    fn dropping_the_handle_kills_the_child_and_its_children() {
        let (send, lines) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let provider = Provider::spawn(
            Spec {
                diagnostics: Default::default(),
                program: Path::new("/bin/sh"),
                args: vec!["-c".into(), "sleep 300 & echo $!; wait".into()],
                env: vec![("PATH".into(), "/bin:/usr/bin".into())],
                cwd: dir.path(),
                within: None,
            },
            send,
        )
        .unwrap();
        let shell = provider.id() as i32;
        let Line::Text(grandchild) = lines.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("no pid");
        };
        let grandchild: i32 = grandchild.trim().parse().unwrap();
        assert!(alive(shell) && alive(grandchild));
        drop(provider);
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(grandchild), "the grandchild outlived its provider");
        assert!(matches!(
            lines.recv_timeout(Duration::from_secs(5)),
            Ok(Line::Closed)
        ));
    }
}
