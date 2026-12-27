//! The two processes of `evb-update-helper`: the root installer that polkit
//! starts and the user's own waiter that opens the app again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek as _, Write as _};
use std::os::fd::{AsFd, AsRawFd as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    Attempted, Fields, HANDOFF_LOCK_FILE, Installed, Packages, RESULT_FILE, Reply, Site, answer,
    partial, read_line, serve,
};
use crate::{Blocked, Identity, Problem, Refusal, StageLock, Updater};

const LOG_FILE: &str = "apt.log";
/// Reserved for the result, which holds at most [`DETAIL_BYTES`] of output.
const RESULT_BYTES: usize = 64 * 1024;
/// The end of apt's output, where it says what went wrong.
const DETAIL_BYTES: usize = 4 * 1024;
/// All that a system tool gets to see of an environment.
const ENVIRONMENT: [(&str, &str); 5] = [
    ("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"),
    ("HOME", "/root"),
    ("LC_ALL", "C"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("NEEDRESTART_SUSPEND", "1"),
];
/// How long an installation may take before the waiter says so and ends. An
/// installation that hangs would otherwise leave the user with nothing.
pub const PATIENCE: Duration = Duration::from_secs(15 * 60);
/// How long a tool may take that only asks or tells something.
const ANSWER: Duration = Duration::from_secs(5);
/// How long a tool may take that reads a package or dpkg's records.
const READING: Duration = Duration::from_secs(60);
/// How long apt may resolve and download while the user looks at the app.
const DOWNLOADING: Duration = Duration::from_secs(10 * 60);
/// How long the user waits for an earlier installation to be finished. It goes
/// on after that.
const SETTLING: Duration = Duration::from_secs(5 * 60);
/// For an app that did not hand the message over in the user's language.
const STILL_INSTALLING: &str = "The last update is not finished: your system is still installing it. Wait a few minutes, then open the app again. If this does not end, restart the computer.";
const INCOMPLETE: &str = "The update stopped halfway, so the app may not open any more. If the disk is full, free up some space. Then open a terminal and run “sudo dpkg --configure -a”. If the app still does not open, install it again from the website.";
/// dpkg's journal. It holds numbered files only while dpkg works, or after it
/// was killed.
const DPKG_JOURNAL: &str = "/var/lib/dpkg/updates";

/// `--install`, as root.
pub fn install() -> ExitCode {
    let package = Identity::THIS_BUILD.package_name();
    let dir = PathBuf::from(format!("/var/cache/{package}-updater"));
    let mut output = io::stdout().lock();
    if let Err(error) = private_directory(&dir) {
        let Blocked { problem, detail } = Refusal::Storage(error.to_string()).into();
        answer(&mut output, &Reply::Refused { problem, detail });
        return ExitCode::FAILURE;
    }
    let system = System {
        package,
        log: dir.join(LOG_FILE),
        gone: || let_go(&io::stdin()),
    };
    let site = Site {
        package,
        dir: &dir,
        packages: &system,
        updater: &Updater::for_this_build_through,
    };
    serve(&site, &mut io::stdin().lock(), &mut output);
    ExitCode::SUCCESS
}

/// `--relaunch`, as the user. Standard input is the installer's output. The app
/// commits the install only after `ready` on standard output and exits only
/// after `committed`, because from then on nobody else keeps the result or
/// opens the app again. `tag` is the release the installer works on, and `notice`
/// is shown if that does not end within `patience`, `incomplete` if it leaves a
/// package that dpkg has to finish or an app that does not start. An app from
/// before this package can have started this without them.
pub fn relaunch(
    staging: &Path,
    tag: Option<&str>,
    notice: Option<&str>,
    incomplete: Option<&str>,
    patience: Duration,
) -> ExitCode {
    // The package replaces this file, so find the app beside it first.
    let app = std::env::current_exe()
        .map(|helper| helper.with_file_name(Identity::THIS_BUILD.package_name()));
    let mut output = io::stdout().lock();
    let (app, (lock, partial)) = match app.and_then(|app| Ok((app, hold(staging)?))) {
        Ok(held) => held,
        Err(error) => {
            let problem = match error.kind() {
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Problem::NoSpace,
                _ => Problem::Other,
            };
            let detail = format!("{}: {error}", staging.display());
            answer(&mut output, &Reply::Refused { problem, detail });
            return ExitCode::FAILURE;
        }
    };
    answer(&mut output, &Reply::Ready);
    let mut input = io::stdin().lock();
    let first = read_line(&mut input).ok();
    if first.and_then(|line| serde_json::from_slice::<Reply>(&line).ok()) != Some(Reply::Committed)
    {
        // Nothing was installed and the app was not asked to close.
        return ExitCode::FAILURE;
    }
    drop(input);
    answer(&mut output, &Reply::Committed);
    let deadline = Instant::now() + patience;
    let mut result = Vec::new();
    if let Some(tag) = tag {
        let attempted = Attempted { tag: tag.into() };
        result = serde_json::to_vec(&attempted).expect("a tag is plain data");
        result.push(b'\n');
    }
    let room = RESULT_BYTES.saturating_sub(result.len()) as u64;
    // What a broken pipe leaves is judged by its last whole answer.
    let answers = within(patience, move || {
        let mut answers = Vec::new();
        let _ = io::stdin().lock().take(room).read_to_end(&mut answers);
        answers
    });
    // apt outlives a helper that was killed, and the app on the disk is the old
    // one until it is done.
    let done = answers.is_some()
        && ended(deadline, || {
            work(Identity::THIS_BUILD.package_name()) != Work::Ended
        });
    result.extend(answers.unwrap_or_default());
    if let Err(error) = keep_result(staging, partial, &result) {
        eprintln!("evb-update-helper: {error}");
    }
    drop(lock);
    if !done {
        // The package may still be replacing the app. The result has no answer,
        // and the next start by hand looks at the installation again.
        eprintln!("evb-update-helper: the installation did not end");
        tell(notice.unwrap_or(STILL_INSTALLING));
        return ExitCode::FAILURE;
    }
    let incomplete = incomplete.unwrap_or(INCOMPLETE);
    let known = complete(Identity::THIS_BUILD.package_name()) == Some(false);
    if known {
        // The app may be whole all the same, or start and then fail.
        tell(incomplete);
    }
    let error = Command::new(&app)
        .stdin(Stdio::null())
        // Its reader was the app that has closed.
        .stdout(Stdio::null())
        .current_dir("/")
        .exec();
    eprintln!("evb-update-helper: {}: {error}", app.display());
    if !known {
        tell(incomplete);
    }
    ExitCode::FAILURE
}

/// What `work` returns, unless it takes longer than `limit`.
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (finished, result) = mpsc::channel();
    thread::spawn(move || finished.send(work()));
    result.recv_timeout(limit).ok()
}

/// Whether `works` turns false before `deadline`.
fn ended(deadline: Instant, mut works: impl FnMut() -> bool) -> bool {
    while works() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(
            Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    true
}

/// Shows `notice` in the user's session, whose environment this process has. It
/// does not wait until the user has read it. No desktop has all three tools.
pub fn tell(notice: &str) {
    let name = Identity::THIS_BUILD.product_name();
    let quiet = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        command
    };
    let mut notify = quiet(
        "notify-send",
        &["--urgency=critical", "--app-name", name, name, notice],
    );
    if status_within(&mut notify, ANSWER).is_ok_and(|status| status.success()) {
        return;
    }
    let shown = quiet("kdialog", &["--title", name, "--error", notice])
        .spawn()
        .or_else(|_| {
            quiet(
                "zenity",
                &["--error", "--no-markup", "--title", name, "--text", notice],
            )
            .spawn()
        });
    if let Err(error) = shown {
        eprintln!("evb-update-helper: cannot show a message: {error}");
    }
}

/// Whether the other end of a pipe that is read here was closed, no matter what
/// is still in it. An app that cancels cannot kill a process of root, and one
/// that crashes tells nobody.
fn let_go(input: &impl AsFd) -> bool {
    let mut pipe = libc::pollfd {
        fd: input.as_fd().as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid descriptor, borrowed for the call, which does not wait.
    unsafe { libc::poll(&mut pipe, 1, 0) == 1 }
}

/// How a process ended, or `None` if it still runs after `limit` or when nobody
/// wants its answer any more.
fn wait_within(
    child: &mut Child,
    limit: Duration,
    unwanted: &dyn Fn() -> bool,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        let status = child.try_wait()?;
        if status.is_some() || Instant::now() >= deadline || unwanted() {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// The same for a tool that changes nothing, which is then ended.
fn ask(mut child: Child, limit: Duration, unwanted: &dyn Fn() -> bool) -> io::Result<ExitStatus> {
    if let Some(status) = wait_within(&mut child, limit, unwanted)? {
        return Ok(status);
    }
    let _ = child.kill();
    // It is gone at once unless the kernel holds it, and then nobody may wait
    // for it either.
    thread::spawn(move || child.wait());
    Err(io::ErrorKind::TimedOut.into())
}

fn status_within(command: &mut Command, limit: Duration) -> io::Result<ExitStatus> {
    ask(command.spawn()?, limit, &|| false)
}

fn output_within(
    command: &mut Command,
    limit: Duration,
    unwanted: &dyn Fn() -> bool,
) -> io::Result<Output> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().map(collect);
    let stderr = child.stderr.take().map(collect);
    let status = ask(child, limit, unwanted)?;
    // Something it left behind may hold its pipes for ever.
    let said = |pipe: Option<Receiver<Vec<u8>>>| {
        pipe.and_then(|pipe| pipe.recv_timeout(ANSWER).ok())
            .ok_or(io::ErrorKind::TimedOut)
    };
    Ok(Output {
        status,
        stdout: said(stdout)?,
        stderr: said(stderr)?,
    })
}

fn collect(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (finished, all) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        finished.send(bytes)
    });
    all
}

/// The lock, and the file for the result with its room on the disk.
fn hold(staging: &Path) -> io::Result<(StageLock, File)> {
    let lock = handoff_lock(staging)?;
    let partial = partial(staging);
    if let Err(error) = fs::remove_file(&partial)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    let mut file = File::create_new(partial)?;
    reserve(&mut file)?;
    Ok((lock, file))
}

/// Takes the room for the result now, because the update itself may fill the
/// disk. Empty lines, so what the result does not overwrite says nothing.
fn reserve(file: &mut File) -> io::Result<()> {
    file.write_all(&[b'\n'; RESULT_BYTES])?;
    file.sync_all()
}

fn handoff_lock(staging: &Path) -> io::Result<StageLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(staging.join(HANDOFF_LOCK_FILE))?;
    Ok(StageLock::try_lock(file)?)
}

fn keep_result(staging: &Path, mut file: File, answers: &[u8]) -> io::Result<()> {
    file.rewind()?;
    file.write_all(answers)?;
    file.sync_all()?;
    fs::rename(partial(staging), staging.join(RESULT_FILE))
}

/// A directory that nobody but root can enter, and that nobody else made.
fn private_directory(dir: &Path) -> io::Result<()> {
    if let Err(error) = DirBuilder::new().mode(0o700).create(dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let found = fs::symlink_metadata(dir)?;
    if found.is_dir() && found.uid() == 0 && found.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not private to root", dir.display()),
        ))
    }
}

struct System {
    package: &'static str,
    log: PathBuf,
    /// Whether the app has let go of the installer. Before the commit that
    /// cancels the install, after it the app has only closed.
    gone: fn() -> bool,
}

impl Packages for System {
    fn installed(&self) -> Result<Option<Installed>, String> {
        installed(self.package, READING)
    }

    fn settle(&self) -> Result<(), String> {
        if work(self.package) != Work::Ended {
            return Err(UNSETTLED.into());
        }
        if !interrupted(Path::new(DPKG_JOURNAL)) && self.installed()?.is_none_or(|it| it.complete) {
            return Ok(());
        }
        let log = self.log()?;
        // Everything that was cut off, because apt works on nothing before.
        let mut dpkg = start(self.detached("dpkg").args(CONFIGURE).arg("--pending"), &log)?;
        if settled(&mut dpkg, SETTLING, &self.gone)? {
            return Ok(());
        }
        Err(self.logged())
    }

    fn fields(&self, deb: &Path) -> Result<Fields, String> {
        let mut command = tool("dpkg-deb");
        command
            .args([
                "--showformat=${Package}\\n${Version}\\n${Architecture}\\n${Installed-Size}\\n",
                "--show",
            ])
            .arg(deb);
        let output = output_within(&mut command, READING, &self.gone)
            .map_err(|error| format!("dpkg-deb: {error}"))?;
        if !output.status.success() {
            return Err(said(&output.stderr));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines().map(str::to_owned);
        let mut next = || {
            lines
                .next()
                .ok_or_else(|| "the deb lacks control fields".to_owned())
        };
        Ok(Fields {
            package: next()?,
            version: next()?,
            architecture: next()?,
            // In KiB. A deb without it is measured by apt instead.
            installed_bytes: next()?.parse::<u64>().unwrap_or(0).saturating_mul(1024),
        })
    }

    fn free_bytes(&self) -> Option<u64> {
        let app = std::env::current_exe().ok()?;
        let mut command = tool("df");
        command
            .args(["--output=avail", "--block-size=1"])
            .arg(app.parent()?);
        let output = output_within(&mut command, ANSWER, &self.gone).ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .nth(1)?
            .trim()
            .parse()
            .ok()
    }

    fn prepare(&self, deb: &Path) -> Result<(), String> {
        // Short, because the user is looking at the app.
        let mut command = apt(tool("apt-get"), 5);
        command.arg("--download-only").arg(deb);
        let output = output_within(&mut command, DOWNLOADING, &self.gone).map_err(|error| {
            match error.kind() {
                io::ErrorKind::TimedOut => "apt-get: Unable to fetch in time".into(),
                _ => format!("apt-get: {error}"),
            }
        })?;
        if output.status.success() {
            return Ok(());
        }
        Err(said(&[output.stdout, output.stderr].concat()))
    }

    fn install(&self, deb: &Path) -> Result<(), String> {
        let log = self.log()?;
        let mut both = self.detached("sh");
        // systemd reads `$` in an argument as one of its variables.
        both.args(["-c", &INSTALL.replace('$', "$$"), self.package, "apt-get"]);
        let done = run(apt(both, 60).arg(deb), &log)?;
        if done { Ok(()) } else { Err(self.logged()) }
    }
}

impl System {
    /// A file, because a maintainer script may leave a process behind that
    /// would keep a pipe open, and because it outlives this helper.
    fn log(&self) -> Result<File, String> {
        File::create(&self.log).map_err(|error| format!("{}: {error}", self.log.display()))
    }

    fn logged(&self) -> String {
        fs::read(&self.log).map_or_else(|error| error.to_string(), |bytes| said(&bytes))
    }

    fn detached(&self, program: &str) -> Command {
        detached(self.package, program)
    }
}

/// Settings the user changed stay as they are.
const CONFIGURE: [&str; 3] = ["--force-confdef", "--force-confold", "--configure"];

/// Runs its arguments, which are apt, for the package in `$0`. Unpacked but not
/// set up: finish it instead of leaving it broken. One unit does both, so that
/// the end of the unit is the end of all work on the package.
const INSTALL: &str = r#""$@" && exit
[ "$(dpkg-query -W -f='${db:Status-Status}' "$0")" = installed ] && exit 1
exec dpkg --force-confdef --force-confold --configure "$0""#;

/// What `Problem::Busy` is recognised by.
const UNSETTLED: &str = "the last update is still being installed";

fn start(command: &mut Command, log: &File) -> Result<Child, String> {
    let output = || log.try_clone().map_err(|error| error.to_string());
    command
        .stdout(output()?)
        .stderr(output()?)
        .spawn()
        .map_err(|error| error.to_string())
}

fn run(command: &mut Command, log: &File) -> Result<bool, String> {
    let status = start(command, log)?
        .wait()
        .map_err(|error| error.to_string())?;
    Ok(status.success())
}

/// Whether dpkg succeeded. It changes packages, so without an answer in time it
/// is left to finish.
fn settled(dpkg: &mut Child, limit: Duration, unwanted: &dyn Fn() -> bool) -> Result<bool, String> {
    wait_within(dpkg, limit, unwanted)
        .map_err(|error| error.to_string())?
        .map(|status| status.success())
        .ok_or_else(|| UNSETTLED.to_owned())
}

/// What is known of the work on our package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Running,
    Ended,
    /// There is a unit, but systemd does not say what it does.
    Unknown,
}

/// Whether apt or dpkg works for an update, with or without the helper that
/// started it, and whoever asked for it. Everybody may ask that. The file for a
/// unit of [`detached`] exists as long as systemd knows the unit, and is gone
/// after a restart of the computer. Usually there is none, and that is all this
/// looks at.
pub fn work(package: &str) -> Work {
    let unit = unit(package);
    work_of(
        &Path::new("/run/systemd/transient").join(&unit),
        tool("systemctl").args(["is-active", &unit]),
        ANSWER,
    )
}

fn work_of(file: &Path, systemctl: &mut Command, limit: Duration) -> Work {
    // systemd may know more than a look that failed.
    if matches!(file.try_exists(), Ok(false)) {
        return Work::Ended;
    }
    // The exit status is the same for a unit that is just starting or stopping.
    match output_within(systemctl, limit, &|| false) {
        Ok(output) => match output.stdout.trim_ascii() {
            b"inactive" | b"failed" => Work::Ended,
            b"active" | b"activating" | b"deactivating" | b"reloading" => Work::Running,
            _ => Work::Unknown,
        },
        Err(_) => Work::Unknown,
    }
}

fn unit(package: &str) -> String {
    format!("{package}-update.service")
}

/// A tool that changes packages, out of reach of whatever ends the user's
/// session or this helper. Being root is not enough: polkit leaves the helper
/// in the user's control group, and a logout kills that group as a whole. A
/// system unit has its own. SIGCONT asks for nothing, so a shutdown waits for
/// the tool to finish instead of cutting it off. Nobody could tell when a tool
/// without a unit is done, so a system without systemd is updated by hand.
fn detached(package: &str, program: &str) -> Command {
    let mut command = tool("systemd-run");
    command
        .args(["--quiet", "--collect", "--wait", "--pipe"])
        .arg(format!("--unit={}", unit(package)))
        .args(["--property=Type=exec", "--property=KillMode=process"])
        .args([
            "--property=KillSignal=SIGCONT",
            "--property=TimeoutStopSec=5min",
        ])
        .args(ENVIRONMENT.map(|(name, value)| format!("--setenv={name}={value}")))
        .args(["--", program]);
    command
}

/// Whether dpkg has finished with our package. `None` when it does not say so
/// at once.
pub fn complete(package: &str) -> Option<bool> {
    Some(installed(package, ANSWER).ok()??.complete)
}

fn installed(package: &str, limit: Duration) -> Result<Option<Installed>, String> {
    let output = output_within(
        tool("dpkg-query").args(["-W", "-f=${db:Status-Status}\\t${Version}", package]),
        limit,
        &|| false,
    )
    .map_err(|error| format!("dpkg-query: {error}"))?;
    // An unknown package is an error exit, a removed one another status.
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(output.status.success().then(|| state(&text)).flatten())
}

/// What dpkg-query says about our package. Its settings alone are no install.
fn state(text: &str) -> Option<Installed> {
    let (status, version) = text.split_once('\t')?;
    (!matches!(status, "not-installed" | "config-files")).then(|| Installed {
        version: version.to_owned(),
        complete: status == "installed",
    })
}

fn interrupted(journal: &Path) -> bool {
    fs::read_dir(journal).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            !name.is_empty() && name.as_encoded_bytes().iter().all(u8::is_ascii_digit)
        })
    })
}

/// `apt-get install`, never removing a package or replacing a changed setting.
fn apt(mut command: Command, lock_seconds: u32) -> Command {
    command
        .args(["install", "--yes", "--no-remove", "--no-install-recommends"])
        .args(["-o", "Dpkg::Options::=--force-confdef"])
        .args(["-o", "Dpkg::Options::=--force-confold"])
        .arg("-o")
        .arg(format!("DPkg::Lock::Timeout={lock_seconds}"));
    command
}

/// A system tool with nothing of the user's session but the way it ends. The
/// shell only sets a umask, because the caller's could leave files writable.
fn tool(program: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "umask 022; exec \"$@\"", "sh", program])
        .env_clear()
        .envs(ENVIRONMENT)
        .current_dir("/")
        .stdin(Stdio::null());
    command
}

fn said(output: &[u8]) -> String {
    let end = &output[output.len().saturating_sub(DETAIL_BYTES)..];
    String::from_utf8_lossy(end).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_start_clean() {
        let output = tool("sh")
            .args(["-c", "umask; env"])
            .output()
            .expect("a shell");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with("0022\n"), "{text}");
        assert!(text.contains("LC_ALL=C\n"));
        assert!(!text.contains("CARGO"), "{text}");
    }

    #[test]
    fn a_tool_that_changes_packages_leaves_the_session() {
        let command = detached("evb-viewer", "dpkg");
        let args: Vec<_> = command.get_args().filter_map(|arg| arg.to_str()).collect();
        assert!(args.contains(&"systemd-run"));
        assert!(args.contains(&"--unit=evb-viewer-update.service"));
        assert!(args.contains(&"--setenv=LC_ALL=C"));
        assert_eq!(args[args.len() - 2..], ["--", "dpkg"]);
    }

    #[test]
    fn only_a_package_that_is_not_set_up_is_finished() {
        use std::io::Write as _;
        let write_script = |path: &Path, body: &str| {
            // Written by a child process so concurrent forks cannot inherit a write fd (ETXTBSY).
            let mut child = Command::new("/bin/sh")
                .args([
                    "-c",
                    "rm -f -- \"$1\" && cat > \"$1\" && chmod 0755 -- \"$1\"",
                    "sh",
                ])
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        for (apt, status, finished, done) in [
            (0, "installed", false, true),
            (1, "installed", false, false),
            (1, "half-configured", true, true),
        ] {
            let place = tempfile::tempdir().unwrap();
            let mark = place.path().join("finished");
            for (name, text) in [
                ("apt-get", format!("exit {apt}")),
                ("dpkg-query", format!("printf {status}")),
                (
                    "dpkg",
                    format!("printf '%s ' \"$@\" > '{}'", mark.display()),
                ),
            ] {
                let path = place.path().join(name);
                write_script(&path, &format!("#!/bin/sh\n{text}\n"));
            }
            let ended = Command::new("/bin/sh")
                .args(["-c", INSTALL, "evb-viewer", "apt-get", "install"])
                .env("PATH", place.path())
                .status()
                .unwrap();
            assert_eq!(ended.success(), done, "{apt} {status}");
            assert_eq!(
                fs::read_to_string(&mark).ok().as_deref(),
                finished.then_some("--force-confdef --force-confold --configure evb-viewer "),
                "{apt} {status}"
            );
        }
    }

    #[test]
    fn only_a_clear_no_ends_the_wait_for_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x-update.service");
        let says = |script: &str, limit| work_of(&file, tool("sh").args(["-c", script]), limit);
        let long = Duration::from_secs(60);
        // Without a unit nobody is asked, or a start would take longer.
        let asked = dir.path().join("asked");
        let ask = format!("echo active; : > '{}'", asked.display());
        assert_eq!(says(&ask, long), Work::Ended);
        assert!(!asked.exists());

        fs::write(&file, "").unwrap();
        assert_eq!(says(&ask, long), Work::Running);
        assert!(asked.exists());
        for done in ["inactive", "failed"] {
            let answer = says(&format!("echo {done}; exit 3"), long);
            assert_eq!(answer, Work::Ended, "{done}");
        }
        for works in ["active", "activating", "deactivating", "reloading"] {
            let answer = says(&format!("echo {works}; exit 3"), long);
            assert_eq!(answer, Work::Running, "{works}");
        }
        // A look that fails does not say that there is no unit.
        let unseen = file.join("x-update.service");
        for (word, answer) in [("active", Work::Running), ("", Work::Unknown)] {
            assert_eq!(work_of(&unseen, tool("echo").arg(word), long), answer);
        }
        // No connection to systemd, and no answer from it.
        assert_eq!(says("exit 1", long), Work::Unknown);
        let start = Instant::now();
        let answer = says("exec sleep 60", Duration::from_millis(100));
        assert_eq!(answer, Work::Unknown);
        assert!(start.elapsed() < Duration::from_secs(30));

        let soon = || Instant::now() + Duration::from_millis(100);
        assert!(!ended(soon(), || true));
        let mut looks = 0;
        assert!(ended(Instant::now() + Duration::from_secs(60), || {
            looks += 1;
            looks < 2
        }));
    }

    #[test]
    fn a_tool_that_only_reads_is_ended_when_it_hangs_or_nobody_wants_it() {
        let hangs = || {
            let mut command = tool("sh");
            command.args(["-c", "echo $$; exec sleep 60"]);
            command
        };
        let (soon, late) = (Duration::from_millis(100), Duration::from_secs(50));
        let start = Instant::now();
        assert!(output_within(&mut hangs(), soon, &|| false).is_err());
        assert!(output_within(&mut hangs(), late, &|| true).is_err());
        // It ends, but something it started keeps the pipe.
        let mut leaves = tool("sh");
        leaves.args(["-c", "sleep 60 & exit 0"]);
        assert!(output_within(&mut leaves, late, &|| false).is_err());
        assert!(start.elapsed() < Duration::from_secs(40));

        let mut child = hangs().stdout(Stdio::null()).spawn().unwrap();
        let process = PathBuf::from(format!("/proc/{}", child.id()));
        assert!(wait_within(&mut child, soon, &|| false).unwrap().is_none());
        assert!(process.exists());
        assert!(ask(child, soon, &|| false).is_err());
        assert!(ended(Instant::now() + late, || process.exists()));

        let mut works = tool("sh");
        works.args(["-c", "echo yes; echo no >&2; exit 3"]);
        let output = output_within(&mut works, late, &|| false).unwrap();
        assert_eq!(output.stdout, b"yes\n");
        assert_eq!(output.stderr, b"no\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_package_change_goes_on_when_nobody_waits_for_it() {
        let place = tempfile::tempdir().unwrap();
        let log = File::create(place.path().join("log")).unwrap();
        for (name, limit, unwanted) in [
            ("late", Duration::from_millis(50), false),
            ("gone", Duration::from_secs(60), true),
        ] {
            let done = place.path().join(name);
            let mut command = tool("sh");
            command.args(["-c", "sleep 1; : > \"$1\"", "sh"]).arg(&done);
            let mut dpkg = start(&mut command, &log).unwrap();
            let said = settled(&mut dpkg, limit, &|| unwanted).unwrap_err();
            assert_eq!(super::super::apt_problem(&said), Problem::Busy);
            assert!(!done.exists());
            assert!(dpkg.wait().unwrap().success());
            assert!(done.exists());
        }
    }

    #[test]
    fn an_app_that_lets_go_is_noticed_before_its_bytes_are_read() {
        let (mut input, mut app) = io::pipe().unwrap();
        assert!(!let_go(&input));
        app.write_all(b"half a package").unwrap();
        assert!(!let_go(&input));
        drop(app);

        // A concurrent spawn can hold a copy of the writer between fork and exec.
        // Wait for the last writer, ignoring the readable bytes already in the pipe.
        let mut pipe = libc::pollfd {
            fd: input.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "pipe writer still open");
            // SAFETY: one valid descriptor, borrowed from input for this call.
            let ready = unsafe { libc::poll(&mut pipe, 1, left.as_millis() as libc::c_int) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            assert_eq!(ready, 1, "expected the pipe to hang up");
            assert_ne!(pipe.revents & libc::POLLHUP, 0);
            break;
        }
        assert!(let_go(&input));
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"half a package");
    }

    #[test]
    fn a_killed_dpkg_leaves_traces() {
        let known = |status: &str| state(&format!("{status}\t0.1.638")).map(|it| it.complete);
        assert_eq!(known("installed"), Some(true));
        for cut in ["half-installed", "unpacked", "half-configured"] {
            assert_eq!(known(cut), Some(false), "{cut}");
        }
        assert_eq!(known("config-files"), None);
        assert_eq!(state(""), None);

        let journal = tempfile::tempdir().unwrap();
        fs::write(journal.path().join("tmp.i"), "").unwrap();
        assert!(!interrupted(journal.path()));
        fs::write(journal.path().join("0003"), "").unwrap();
        assert!(interrupted(journal.path()));
        assert!(!interrupted(&journal.path().join("missing")));
    }

    #[test]
    fn only_a_private_directory_of_root_is_accepted() {
        let root = tempfile::tempdir().unwrap();
        let open = root.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&open, &link).unwrap();
        for dir in [&open, &link] {
            assert_eq!(
                private_directory(dir).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }

    #[test]
    fn a_result_replaces_the_last_one_and_the_lock_is_exclusive() {
        let staging = tempfile::tempdir().unwrap();
        // Left by a waiter that was ended before the commit.
        fs::write(
            partial(staging.path()),
            "a much longer line than the answer",
        )
        .unwrap();
        for answers in [&b"old"[..], b"{\"state\":\"installed\"}\n"] {
            let (_lock, file) = hold(staging.path()).unwrap();
            let size = || fs::metadata(partial(staging.path())).unwrap().len();
            assert_eq!(size(), RESULT_BYTES as u64);
            keep_result(staging.path(), file, answers).unwrap();
        }
        // A full disk is met before the commit, not with the result in hand.
        let mut full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        assert_eq!(
            reserve(&mut full).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(
            super::super::take_result(staging.path()).unwrap(),
            Some((Reply::Installed, None))
        );
        let lock = handoff_lock(staging.path()).unwrap();
        assert!(handoff_lock(staging.path()).is_err());
        drop(lock);
        assert!(handoff_lock(staging.path()).is_ok());
    }
}
