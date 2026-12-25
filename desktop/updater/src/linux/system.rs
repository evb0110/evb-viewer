//! The two processes of `evb-update-helper`: the root installer that polkit
//! starts and the user's own waiter that opens the app again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use super::{
    Attempted, Fields, HANDOFF_LOCK_FILE, Installed, Packages, RESULT_FILE, Reply, Site, answer,
    read_line, serve,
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
/// opens the app again. `tag` is the release the installer works on. An app from
/// before this package can have started this without it.
pub fn relaunch(staging: &Path, tag: Option<&str>) -> ExitCode {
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
    answer(&mut output, &Reply::Committed);
    let mut result = Vec::new();
    if let Some(tag) = tag {
        let attempted = Attempted { tag: tag.into() };
        result = serde_json::to_vec(&attempted).expect("a tag is plain data");
        result.push(b'\n');
    }
    let room = RESULT_BYTES.saturating_sub(result.len()) as u64;
    // What a broken pipe leaves is judged by its last whole answer.
    let _ = input.take(room).read_to_end(&mut result);
    // apt outlives a helper that was killed, and the app on the disk is the old
    // one until it is done.
    while installing(Identity::THIS_BUILD.package_name()) {
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Err(error) = keep_result(staging, partial, &result) {
        eprintln!("evb-update-helper: {error}");
    }
    drop(lock);
    let error = Command::new(&app)
        .stdin(Stdio::null())
        // Its reader was the app that has closed.
        .stdout(Stdio::null())
        .current_dir("/")
        .exec();
    eprintln!("evb-update-helper: {}: {error}", app.display());
    ExitCode::FAILURE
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

fn partial(staging: &Path) -> PathBuf {
    staging.join(format!("{RESULT_FILE}.partial"))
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
}

impl Packages for System {
    fn installed(&self) -> Result<Option<Installed>, String> {
        let output = tool("dpkg-query")
            .args(["-W", "-f=${db:Status-Status}\\t${Version}", self.package])
            .output()
            .map_err(|error| format!("dpkg-query: {error}"))?;
        // An unknown package is an error exit, a removed one another status.
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(output.status.success().then(|| state(&text)).flatten())
    }

    fn settle(&self) -> Result<(), String> {
        if installing(self.package) {
            return Err("the last update is still being installed".into());
        }
        if !interrupted(Path::new(DPKG_JOURNAL)) && self.installed()?.is_none_or(|it| it.complete) {
            return Ok(());
        }
        let log = self.log()?;
        // Everything that was cut off, because apt works on nothing before.
        if run(self.detached("dpkg").args(CONFIGURE).arg("--pending"), &log)? {
            return Ok(());
        }
        Err(self.logged())
    }

    fn fields(&self, deb: &Path) -> Result<Fields, String> {
        let output = tool("dpkg-deb")
            .args([
                "--showformat=${Package}\\n${Version}\\n${Architecture}\\n${Installed-Size}\\n",
                "--show",
            ])
            .arg(deb)
            .output()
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
        let output = tool("df")
            .args(["--output=avail", "--block-size=1"])
            .arg(app.parent()?)
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .nth(1)?
            .trim()
            .parse()
            .ok()
    }

    fn prepare(&self, deb: &Path) -> Result<(), String> {
        // Short, because the user is looking at the app.
        let output = apt(tool("apt-get"), 5)
            .arg("--download-only")
            .arg(deb)
            .output()
            .map_err(|error| format!("apt-get: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        Err(said(&[output.stdout, output.stderr].concat()))
    }

    fn install(&self, deb: &Path) -> Result<(), String> {
        let log = self.log()?;
        let mut done = run(apt(self.detached("apt-get"), 60).arg(deb), &log)?;
        if !done && self.installed()?.is_some_and(|it| !it.complete) {
            // Unpacked but not set up: finish it instead of leaving it broken.
            done = run(
                self.detached("dpkg").args(CONFIGURE).arg(self.package),
                &log,
            )?;
        }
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
        detached(self.package, program, systemd())
    }
}

/// Settings the user changed stay as they are.
const CONFIGURE: [&str; 3] = ["--force-confdef", "--force-confold", "--configure"];

fn run(command: &mut Command, log: &File) -> Result<bool, String> {
    let output = || log.try_clone().map_err(|error| error.to_string());
    let status = command
        .stdout(output()?)
        .stderr(output()?)
        .status()
        .map_err(|error| error.to_string())?;
    Ok(status.success())
}

fn systemd() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

/// Whether apt or dpkg still works for an update, with or without the helper
/// that started it. Everybody may ask that.
fn installing(package: &str) -> bool {
    systemd()
        && tool("systemctl")
            .args(["is-active", "--quiet"])
            .args([unit(package, "apt-get"), unit(package, "dpkg")])
            .status()
            .is_ok_and(|status| status.success())
}

fn unit(package: &str, program: &str) -> String {
    format!("{package}-update-{program}.service")
}

/// A tool that changes packages, out of reach of whatever ends the user's
/// session or this helper. Being root is not enough: polkit leaves the helper
/// in the user's control group, and a logout kills that group as a whole. A
/// system unit has its own. SIGCONT asks for nothing, so a shutdown waits for
/// the tool to finish instead of cutting it off.
fn detached(package: &str, program: &str, systemd: bool) -> Command {
    if !systemd {
        let mut command = tool("setsid");
        command.args(["--wait", program]);
        return command;
    }
    let mut command = tool("systemd-run");
    command
        .args(["--quiet", "--collect", "--wait", "--pipe"])
        .arg(format!("--unit={}", unit(package, program)))
        .args(["--property=Type=exec", "--property=KillMode=process"])
        .args([
            "--property=KillSignal=SIGCONT",
            "--property=TimeoutStopSec=5min",
        ])
        .args(ENVIRONMENT.map(|(name, value)| format!("--setenv={name}={value}")))
        .args(["--", program]);
    command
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
        let command = detached("evb-viewer", "apt-get", true);
        let args: Vec<_> = command.get_args().filter_map(|arg| arg.to_str()).collect();
        assert!(args.contains(&"systemd-run"));
        assert!(args.contains(&"--unit=evb-viewer-update-apt-get.service"));
        assert!(args.contains(&"--setenv=LC_ALL=C"));
        assert_eq!(args[args.len() - 2..], ["--", "apt-get"]);

        // Field 6 of its stat is the session, field 1 the process itself.
        let output = detached("evb-viewer", "sh", false)
            .args([
                "-c",
                "read -r pid _ _ _ _ session _ < /proc/$$/stat; echo $pid $session; exit 3",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let (pid, session) = text.trim().split_once(' ').unwrap();
        assert_eq!(pid, session);
        assert_eq!(output.status.code(), Some(3));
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
