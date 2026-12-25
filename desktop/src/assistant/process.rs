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
    sync::{Arc, Mutex, Weak, mpsc},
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
pub struct Children(Arc<Mutex<Roster>>);

#[derive(Default)]
struct Roster {
    ended: bool,
    trees: Vec<Weak<Tree>>,
}

impl Children {
    /// Kills every running tree without waiting and refuses later children.
    pub fn end(&self) {
        let mut roster = self.0.lock().unwrap();
        roster.ended = true;
        for tree in roster.trees.drain(..).filter_map(|tree| tree.upgrade()) {
            tree.kill();
        }
    }

    pub fn ended(&self) -> bool {
        self.0.lock().unwrap().ended
    }
}

/// Starts a child, listed in `within` before an `end` there can miss it. `spawn` also gives what ends it.
pub(super) fn start(
    within: Option<&Children>,
    spawn: impl FnOnce() -> io::Result<(Child, Option<Root>)>,
) -> io::Result<(Child, Arc<Tree>)> {
    let mut roster = within.map(|children| children.0.lock().unwrap());
    if roster.as_ref().is_some_and(|roster| roster.ended) {
        return Err(io::Error::other("the assistant is closing"));
    }
    let (child, root) = spawn()?;
    let tree = Arc::new(Tree(Mutex::new(root)));
    if let Some(roster) = &mut roster {
        roster.trees.retain(|tree| tree.strong_count() > 0);
        roster.trees.push(Arc::downgrade(&tree));
    }
    Ok((child, tree))
}

/// What ends a child and everything it started, from any thread: its process
/// group on Unix, the launcher's control pipe on Windows. `None` once reaped.
pub(super) struct Tree(Mutex<Option<Root>>);
#[cfg(unix)]
pub(super) type Root = libc::pid_t;
#[cfg(windows)]
pub(super) type Root = std::fs::File;

impl Tree {
    /// Asks for the end of the tree; never waits for it.
    fn kill(&self) {
        let root = self.0.lock().unwrap();
        #[cfg(unix)]
        if let Some(group) = *root {
            // SAFETY: the child leads its own group; this reaches what it started.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(mut job) = root.as_ref() {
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
        let (mut child, tree) = start(spec.within, || {
            let (mut command, _job) = command(spec.program, &spec.args)?;
            command
                .env_clear()
                .envs(spec.env.iter().map(|(k, v)| (k, v)))
                .current_dir(spec.cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let child = command.spawn()?;
            #[cfg(unix)]
            let root = Some(child.id() as libc::pid_t);
            #[cfg(windows)]
            let root = _job;
            Ok((child, root))
        })?;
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
                let mut stderr = stderr;
                let mut buffer = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    let mut tail = sink.lock().unwrap();
                    tail.extend(&buffer[..n]);
                    while tail.len() > STDERR_TAIL {
                        tail.pop_front();
                    }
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
    assert_eq!(argv[2], "--");
    assert_eq!(argv[3], program.as_os_str());
    assert_eq!(argv[4], args[0].as_os_str());
    assert_eq!(argv[5], args[1].as_os_str());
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

    #[test]
    fn dropping_the_handle_kills_the_child_and_its_children() {
        let (send, lines) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let provider = Provider::spawn(
            Spec {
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
