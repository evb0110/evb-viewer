//! System tools with a deadline, and which processes run from a bundle.

use std::ffi::{OsStr, c_int, c_uint, c_void};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "fixture")]
thread_local! {
    pub(super) static UNREADABLE: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    pub(super) static TIMEOUT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

pub(crate) struct ToolOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Runs an absolute-path system tool with no stdin and kills it at the
/// deadline, which also ends the wait for something it started that keeps its
/// output open. The output is drained on threads so a full pipe cannot stall it.
pub(crate) fn run_tool(
    program: &str,
    args: &[&OsStr],
    timeout: Duration,
) -> io::Result<ToolOutput> {
    #[cfg(feature = "fixture")]
    if program == "/usr/bin/codesign" && TIMEOUT.get().is_some_and(|op| args[0] == OsStr::new(op)) {
        TIMEOUT.set(None);
        return Err(io::ErrorKind::TimedOut.into());
    }
    #[cfg(feature = "fixture")]
    if program == "/usr/bin/plutil"
        && UNREADABLE.with_borrow(|path| {
            path.as_ref()
                .is_some_and(|p| args.last() == Some(&p.as_os_str()))
        })
    {
        use std::os::unix::process::ExitStatusExt;
        return Ok(ToolOutput {
            status: ExitStatus::from_raw(1 << 8),
            stdout: String::new(),
            stderr: "could not read file".into(),
        });
    }
    debug_assert!(program.starts_with('/'));
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .envs(std::env::var_os("TMPDIR").map(|dir| ("TMPDIR", dir)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    fn drain(pipe: impl Read + Send + 'static) -> Receiver<io::Result<String>> {
        let (send, text) = mpsc::channel();
        thread::spawn(move || {
            let mut text = Vec::new();
            let read = pipe.take(32 * 1024 * 1024).read_to_end(&mut text);
            let _ = send.send(match read {
                Err(error) => Err(error),
                Ok(_) if text.len() == 32 * 1024 * 1024 => {
                    Err(io::Error::other("system tool output too large"))
                }
                Ok(_) => Ok(String::from_utf8_lossy(&text).into_owned()),
            });
        });
        text
    }
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let deadline = Instant::now() + timeout;
    let late = || {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{program} did not finish in {timeout:?}"),
        )
    };
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(late());
        }
        thread::sleep(Duration::from_millis(10));
    };
    let read = |text: Receiver<io::Result<String>>| {
        text.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| late())?
    };
    Ok(ToolOutput {
        status,
        stdout: read(stdout)?,
        stderr: read(stderr)?,
    })
}

unsafe extern "C" {
    // libproc.h, part of libSystem.
    fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
    fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    fn sysctl(
        name: *mut c_int,
        namelen: c_uint,
        old: *mut c_void,
        old_size: *mut usize,
        new: *mut c_void,
        new_size: usize,
    ) -> c_int;
}

const PROC_PIDPATHINFO_MAXSIZE: usize = 4 * 1024;

/// Executable paths of live processes whose image is inside `dir`, for any
/// user. Uses the kernel's image path, not `argv[0]`, which a process can set.
pub(crate) fn processes_inside(dir: &Path) -> io::Result<Vec<(u32, PathBuf)>> {
    let mut prefix = dir.as_os_str().as_bytes().to_vec();
    prefix.push(b'/');
    // SAFETY: a null buffer asks for the current count only.
    let estimate = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if estimate <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pids = vec![0 as c_int; estimate as usize + 256];
    let bytes = c_int::try_from(pids.len() * size_of::<c_int>()).map_err(io::Error::other)?;
    // SAFETY: the buffer holds `bytes` bytes of c_int.
    let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if count as usize >= pids.len() {
        return Err(io::Error::other("incomplete process snapshot"));
    }
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    let running = pids.iter().take(count as usize).filter(|&&pid| pid > 0);
    Ok(running
        .filter_map(|&pid| {
            let image = image(pid as u32)?;
            let inside = image.as_os_str().as_bytes().starts_with(&prefix);
            inside.then_some((pid as u32, image))
        })
        .collect())
}

/// The executable of a live process of any user. `None` if it has exited, is a
/// zombie or is not ours to inspect.
pub(crate) fn image(pid: u32) -> Option<PathBuf> {
    let pid = c_int::try_from(pid).ok()?;
    let mut path = [0u8; PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: the buffer holds PROC_PIDPATHINFO_MAXSIZE bytes.
    let length = unsafe {
        proc_pidpath(
            pid,
            path.as_mut_ptr().cast(),
            PROC_PIDPATHINFO_MAXSIZE as u32,
        )
    };
    let length = usize::try_from(length).ok().filter(|&length| length > 0)?;
    let image = &path[..length.min(path.len())];
    Some(PathBuf::from(OsStr::from_bytes(image)))
}

/// The processes that keep the app at `bundle` busy: itself and its workers, but
/// not the MCP proxies, which other programs start and hold. Those run on when
/// the bundle is replaced, as they do in an update by Squirrel, and serve the new
/// version. One whose arguments cannot be read, such as another user's, counts.
pub(crate) fn app_processes(bundle: &Path) -> io::Result<Vec<(u32, PathBuf)>> {
    let mut found = processes_inside(bundle)?;
    found.retain(|(pid, _)| !arguments(*pid).is_ok_and(|text| runs_proxy(&text)));
    Ok(found)
}

/// The kernel's copy of the command line: the count, the image, padding, then the
/// arguments and the environment.
fn arguments(pid: u32) -> io::Result<Vec<u8>> {
    const CTL_KERN: c_int = 1;
    const KERN_PROCARGS2: c_int = 49;
    const ARG_MAX: usize = 1024 * 1024;
    let mut name = [CTL_KERN, KERN_PROCARGS2, pid as c_int];
    let mut text = vec![0u8; ARG_MAX];
    let mut size = text.len();
    // SAFETY: `name` has the stated length, and `text` holds `size` bytes.
    let status = unsafe {
        sysctl(
            name.as_mut_ptr(),
            name.len() as c_uint,
            text.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    text.truncate(size);
    Ok(text)
}

fn runs_proxy(text: &[u8]) -> bool {
    let Some((count, rest)) = text.split_first_chunk() else {
        return false;
    };
    let Some(image) = rest.iter().position(|&byte| byte == 0) else {
        return false;
    };
    let rest = &rest[image..];
    let Some(start) = rest.iter().position(|&byte| byte != 0) else {
        return false;
    };
    let count = usize::try_from(c_int::from_ne_bytes(*count)).unwrap_or(0);
    let arguments: Vec<&OsStr> = rest[start..]
        .split(|&byte| byte == 0)
        .take(count)
        .skip(1)
        .map(OsStr::from_bytes)
        .collect();
    crate::mcp_proxy::is_invocation(&arguments)
}

/// Whether Squirrel.Mac's ShipIt is installing into `bundle_id`, from
/// `ps -axo command=`. Same rule as `parseMacShipItInstallRunning` in
/// `electron/updates/checkMacShipItInstallInProgress.ts`: an install job runs
/// `<…/Squirrel.framework/…|…/<bundle_id>.ShipIt>/ShipIt <bundle_id>.ShipIt …`.
/// Relaunch-only invocations, other apps' jobs and shells mentioning ShipIt
/// do not count.
pub(crate) fn parse_shipit_install_running(ps_output: &str, bundle_id: &str) -> bool {
    let job_label = format!("{bundle_id}.ShipIt");
    ps_output
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('/'))
        .any(|line| {
            // The regex `^(/.*)/ShipIt\s+(.+)$` is greedy: the last `/ShipIt<space>`.
            let Some(split) = line
                .match_indices("/ShipIt")
                .map(|(index, _)| index)
                .filter(|&index| line[index + 7..].starts_with(char::is_whitespace))
                .last()
            else {
                return false;
            };
            let executable_dir = &line[..split];
            let args = line[split + 7..].trim_start();
            let squirrel = executable_dir.contains("/Squirrel.framework/")
                || executable_dir.ends_with(&format!("/{job_label}"))
                || executable_dir.contains(&format!("/{job_label}/"));
            squirrel && (args == job_label || args.starts_with(&format!("{job_label} ")))
        })
}

const PS: &str = "/bin/ps";

pub fn shipit_install_running(bundle_id: &str) -> io::Result<bool> {
    let args = [
        OsStr::new("-axww"),
        OsStr::new("-o"),
        OsStr::new("command="),
    ];
    let output = run_tool(PS, &args, Duration::from_secs(10))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "ps failed: {}",
            output.stderr.trim()
        )));
    }
    Ok(parse_shipit_install_running(&output.stdout, bundle_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipit_install_jobs_match_like_the_electron_check() {
        let running = [
            "/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist",
            "/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist",
            "/Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist",
        ];
        for line in running {
            assert!(
                parse_shipit_install_running(&format!("/sbin/launchd\n{line}\n"), "com.evb.viewer"),
                "{line}"
            );
        }
        let idle = [
            "/sbin/launchd",
            "/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt file:///Applications/EVB%20Viewer.app/",
            "/Applications/Other.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt com.other.app.ShipIt /Users/example/Library/Caches/com.other.app.ShipIt/ShipItState.plist",
            "/bin/zsh -c grep /ShipIt com.evb.viewer.ShipIt",
        ]
        .join("\n");
        assert!(!parse_shipit_install_running(&idle, "com.evb.viewer"));
    }

    #[test]
    fn finds_a_process_by_its_kernel_image_path() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("sleeper");
        std::fs::copy("/bin/sleep", &tool).unwrap();
        let mut child = Command::new(&tool).arg("5").spawn().unwrap();
        let dir_path = dir.path().canonicalize().unwrap();
        let found = processes_inside(&dir_path).unwrap();
        assert!(image(child.id()).is_some());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(image(child.id()), None);
        assert_eq!(
            found.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(),
            vec![child.id()]
        );
        assert!(processes_inside(&dir_path).unwrap().is_empty());
        // A sibling whose name only starts with the directory name is outside.
        let mut sibling = dir_path.as_os_str().to_owned();
        sibling.push("-other");
        assert!(processes_inside(Path::new(&sibling)).unwrap().is_empty());
    }

    #[test]
    fn only_the_exact_command_line_is_a_proxy() {
        let script = "/Applications/A.app/Contents/Resources/app.asar/scripts/evb-mcp-proxy.mjs";
        for (arguments, proxy) in [
            (&["--mcp-proxy"][..], true),
            (&[script], true),
            (&[], false),
            (&["/Users/a/--mcp-proxy"], false),
            (&["--mcp-proxy", "a.pdf"], false),
            (&["/Users/a/evb-mcp-proxy.mjs"], false),
        ] {
            let mut text = (arguments.len() as c_int + 1).to_ne_bytes().to_vec();
            text.extend(b"/Applications/A.app/Contents/MacOS/A\0\0\0\0A\0");
            for argument in arguments {
                text.extend(argument.as_bytes());
                text.push(0);
            }
            text.extend(b"HOME=/Users/a\0--mcp-proxy\0");
            assert_eq!(runs_proxy(&text), proxy, "{arguments:?}");
        }
        assert!(!runs_proxy(b""));
    }

    #[test]
    fn tools_are_killed_at_the_deadline() {
        let error = run_tool("/bin/sleep", &[OsStr::new("5")], Duration::from_millis(100))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let output = run_tool("/bin/echo", &[OsStr::new("ok")], Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, "ok\n");
        // It ends at once, but what it started keeps its output open.
        let start = Instant::now();
        let left = [OsStr::new("-c"), OsStr::new("/bin/sleep 20 & echo ok")];
        let error = run_tool("/bin/sh", &left, Duration::from_millis(500)).err();
        assert_eq!(error.unwrap().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
