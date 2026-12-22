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
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

pub const MAX_LINE: usize = super::limits::MAX_PROVIDER_LINE;
const STDERR_TAIL: usize = 4096;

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
}

pub struct Provider {
    child: Child,
    stdin: Option<ChildStdin>,
    #[cfg(windows)]
    job: Option<std::fs::File>,
    stderr: Arc<Mutex<VecDeque<u8>>>,
}

impl Provider {
    pub fn spawn(spec: Spec, lines: mpsc::Sender<Line>) -> io::Result<Self> {
        let (mut command, _job) = command(spec.program, &spec.args)?;
        command
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .current_dir(spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        thread::Builder::new()
            .name("evb-provider-out".into())
            .spawn(move || read_lines(stdout, lines))?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let sink = tail.clone();
        thread::Builder::new()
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
            #[cfg(windows)]
            job: _job,
            stderr: tail,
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
        #[cfg(unix)]
        unsafe {
            // The child leads its own group; this reaches what it started.
            libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            if let Some(mut job) = self.job.take() {
                let _ = job.write_all(b"q");
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline && self.exited().is_none() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    use std::{
        ffi::OsStr,
        os::windows::{ffi::OsStrExt, io::FromRawHandle, process::CommandExt},
        sync::atomic::{AtomicU32, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
            Threading::CREATE_NO_WINDOW,
        },
    };
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        r"\\.\pipe\evb-viewer-next-provider-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
    // SAFETY: the name is NUL-terminated; a fresh handle is owned below.
    let pipe = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let control = unsafe { std::fs::File::from_raw_handle(pipe) };
    let launcher = std::env::current_exe()?.with_file_name("evb-windows-job-launcher.exe");
    let mut command = Command::new(launcher);
    command
        .arg(&name)
        .arg("1")
        .arg("--")
        .arg(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW);
    Ok((command, Some(control)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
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
