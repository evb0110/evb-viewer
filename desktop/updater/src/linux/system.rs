//! The two processes of `evb-update-helper`: the root installer that polkit
//! starts and the user's own waiter that opens the app again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use super::{
    Fields, HANDOFF_LOCK_FILE, Packages, Problem, RESULT_FILE, Refused, Reply, Site, answer, serve,
};
use crate::{Distribution, Identity, Refusal, StageLock, Updater};

const LOG_FILE: &str = "apt.log";
/// The end of apt's output, where it says what went wrong.
const DETAIL_BYTES: usize = 4 * 1024;

/// `--install`, as root.
pub fn install() -> ExitCode {
    let package = Identity::THIS_BUILD.package_name();
    let dir = PathBuf::from(format!("/var/cache/{package}-updater"));
    let mut output = io::stdout().lock();
    if let Err(error) = private_directory(&dir) {
        let Refused(problem, detail) = Refused::from(Refusal::Storage(error.to_string()));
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
        updater: &|proxy| match Identity::THIS_BUILD {
            Identity::Next => Updater::for_this_build_through(Distribution::Direct, proxy),
            _ => Err(Refusal::UnsupportedTarget(
                "this build has no update channel",
            )),
        },
    };
    serve(&site, &mut io::stdin().lock(), &mut output);
    ExitCode::SUCCESS
}

/// `--relaunch`, as the user. Standard input is the installer's output.
pub fn relaunch(staging: &Path) -> ExitCode {
    // The package replaces this file, so find the app beside it first.
    let app = std::env::current_exe()
        .map(|helper| helper.with_file_name(Identity::THIS_BUILD.package_name()));
    let (Ok(app), Ok(lock)) = (app, handoff_lock(staging)) else {
        return ExitCode::FAILURE;
    };
    let mut answers = Vec::new();
    // What a broken pipe leaves is judged by its last whole answer.
    let _ = io::stdin().lock().take(64 * 1024).read_to_end(&mut answers);
    if let Err(error) = keep_result(staging, &answers) {
        eprintln!("evb-update-helper: {error}");
    }
    drop(lock);
    let error = Command::new(&app)
        .stdin(Stdio::null())
        .current_dir("/")
        .exec();
    eprintln!("evb-update-helper: {}: {error}", app.display());
    ExitCode::FAILURE
}

fn handoff_lock(staging: &Path) -> io::Result<StageLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(staging.join(HANDOFF_LOCK_FILE))?;
    Ok(StageLock::try_lock(file)?)
}

fn keep_result(staging: &Path, answers: &[u8]) -> io::Result<()> {
    let partial = staging.join(format!("{RESULT_FILE}.partial"));
    fs::write(&partial, answers)?;
    fs::rename(partial, staging.join(RESULT_FILE))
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
    fn installed(&self) -> Result<Option<String>, String> {
        let output = tool("dpkg-query")
            .args(["-W", "-f=${db:Status-Status}\\t${Version}", self.package])
            .output()
            .map_err(|error| format!("dpkg-query: {error}"))?;
        // An unknown package is an error exit, a removed one another status.
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text
            .strip_prefix("installed\t")
            .filter(|_| output.status.success())
            .map(str::to_owned))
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
        let output = apt(5)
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
        // A file, because a maintainer script may leave a process behind that
        // would keep a pipe open.
        let log = |error: io::Error| format!("{}: {error}", self.log.display());
        let file = File::create(&self.log).map_err(log)?;
        let run = |command: &mut Command| -> Result<bool, String> {
            let status = command
                .stdout(file.try_clone().map_err(log)?)
                .stderr(file.try_clone().map_err(log)?)
                .status()
                .map_err(|error| error.to_string())?;
            Ok(status.success())
        };
        let mut done = run(apt(60).arg(deb))?;
        if !done && self.installed()?.is_none() {
            // Unpacked but not set up: finish it instead of leaving it broken.
            done = run(tool("dpkg").args(["--force-confold", "--configure", self.package]))?;
        }
        if done {
            return Ok(());
        }
        Err(said(&fs::read(&self.log).map_err(log)?))
    }
}

/// `apt-get install`, never removing a package or replacing a changed setting.
fn apt(lock_seconds: u32) -> Command {
    let mut command = tool("apt-get");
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
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", "/root")
        .env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("NEEDRESTART_SUSPEND", "1")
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
        keep_result(staging.path(), b"old").unwrap();
        keep_result(staging.path(), b"{\"state\":\"installed\"}\n").unwrap();
        assert_eq!(
            super::super::take_result(staging.path()).unwrap(),
            Some(Reply::Installed)
        );
        let lock = handoff_lock(staging.path()).unwrap();
        assert!(handoff_lock(staging.path()).is_err());
        drop(lock);
        assert!(handoff_lock(staging.path()).is_ok());
    }
}
