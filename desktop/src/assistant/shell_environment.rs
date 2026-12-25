//! One in-memory environment for all assistant launches, like Stable's
//! assistantShellEnvironment.ts. A desktop launch may lack the user's PATH.
//! Never print or persist a shell path, its output, or its exported values.
#[cfg(unix)]
use super::process::{self, Children};
use std::ffi::{OsStr, OsString};

pub type Vars = Vec<(OsString, OsString)>;

pub fn value<'a>(env: &'a Vars, name: &str) -> Option<&'a OsStr> {
    env.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_os_str())
}

pub struct ShellEnvironment {
    inherited: Vars,
    #[cfg(unix)]
    login: std::sync::OnceLock<Option<Vars>>,
    /// The login shell being asked.
    #[cfg(unix)]
    asking: Children,
    /// How long it may take.
    #[cfg(unix)]
    limit: std::time::Duration,
}

impl ShellEnvironment {
    pub fn new(inherited: Vars) -> Self {
        #[cfg(windows)]
        let inherited = {
            // Windows names are case-insensitive, a copied record is not.
            let mut vars = inherited;
            let path = value(&vars, "PATH").map(OsStr::to_owned).or_else(|| {
                vars.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
                    .map(|(_, v)| v.clone())
            });
            vars.retain(|(k, _)| !k.eq_ignore_ascii_case("PATH"));
            if let Some(path) = path {
                vars.push(("PATH".into(), path));
            }
            vars
        };
        Self {
            inherited,
            #[cfg(unix)]
            login: Default::default(),
            #[cfg(unix)]
            asking: Default::default(),
            #[cfg(unix)]
            limit: std::time::Duration::from_secs(5),
        }
    }

    /// Ends a login shell that is still being asked, with what its profile started, and asks no more.
    pub fn end(&self) {
        #[cfg(unix)]
        self.asking.end();
    }

    /// External server overrides belong to the app, not to the login shell.
    pub fn inherited(&self, name: &str) -> Option<&OsStr> {
        value(&self.inherited, name)
    }

    /// Workers only. Cache a failed attempt too, so a slow profile delays
    /// only the first use. A successful capture includes the profile's unsets.
    pub fn get(&self) -> &Vars {
        #[cfg(unix)]
        if let Some(login) = self.login.get_or_init(|| {
            if self
                .inherited("TERM")
                .is_some_and(|s| !s.is_empty() && s != "dumb")
            {
                return None;
            }
            // Listed until it is reaped, so a quit ends it too.
            let (shell, _listed) = process::start(Some(&self.asking), || {
                let shell = unix::spawn(&self.inherited)
                    .ok_or_else(|| std::io::Error::other("no login shell"))?;
                let group = shell.id() as libc::pid_t;
                Ok((shell, Some(group)))
            })
            .ok()?;
            unix::capture(shell, self.limit)
        }) {
            return login;
        }
        &self.inherited
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        ffi::CStr,
        io::{self, Read},
        os::{
            fd::AsRawFd,
            unix::{ffi::OsStrExt, process::CommandExt},
        },
        path::Path,
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    const START: &str = "__EVB_SHELL_ENV_START__";
    const END: &str = "__EVB_SHELL_ENV_END__";
    const LIMIT: usize = 1024 * 1024;

    fn account_shell() -> Option<OsString> {
        let mut user = std::mem::MaybeUninit::uninit();
        let mut result = std::ptr::null_mut();
        let mut buffer = [0; 16384];
        // SAFETY: getpwuid_r fills user and its strings in buffer on success.
        // Copy the shell before either goes out of scope.
        unsafe {
            if libc::getpwuid_r(
                libc::geteuid(),
                user.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            ) != 0
                || result.is_null()
                || (*result).pw_shell.is_null()
            {
                return None;
            }
            let shell = CStr::from_ptr((*result).pw_shell).to_bytes();
            (!shell.is_empty()).then(|| OsStr::from_bytes(shell).to_owned())
        }
    }

    pub(super) fn spawn(env: &Vars) -> Option<Child> {
        let shell = value(env, "SHELL")
            .filter(|s| !s.is_empty())
            .map(OsStr::to_owned)
            .or_else(account_shell)
            .unwrap_or_else(|| {
                if cfg!(target_os = "macos") {
                    "/bin/zsh"
                } else {
                    "/bin/bash"
                }
                .into()
            });
        let clear = match Path::new(&shell).file_name()?.to_str() {
            Some("bash" | "zsh" | "sh" | "ksh" | "ksh93") => {
                "(trap - DEBUG) 2>/dev/null && trap - DEBUG; "
            }
            _ => "",
        };
        let command = format!(r"{clear}printf '{START}\0'; /usr/bin/env -0; printf '{END}\0'");
        let mut login = Command::new(shell);
        // Match Stable's detached launch. An interactive shell must have no
        // controlling terminal and must lead the group we stop on completion.
        // SAFETY: setsid is async-signal-safe and captures no parent state.
        unsafe {
            login.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        login
            .args(["-ilc", &command])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }

    pub(super) fn capture(mut child: Child, timeout: Duration) -> Option<Vars> {
        let output = read(&mut child, Instant::now() + timeout);
        if !stop(&mut child) {
            return None;
        }
        parse(&output?)
    }

    // A profile can leave stdout open in a background process. Never wait for
    // EOF after a successful exit and a complete frame, or leave a reader behind.
    fn read(child: &mut Child, deadline: Instant) -> Option<Vec<u8>> {
        let mut pipe = child.stdout.take()?;
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut output = Vec::new();
        let mut buf = [0; 8192];
        while Instant::now() < deadline {
            let status = child.try_wait().ok()?;
            if status.is_some_and(|s| !s.success()) {
                return None;
            }
            // SAFETY: poll has one valid descriptor and only this worker reads it.
            match unsafe { libc::poll(&mut fd, 1, 20) } {
                -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => continue,
                -1 => return None,
                0 if status.is_some() => return Some(output),
                0 => continue,
                _ => {}
            }
            let count = pipe.read(&mut buf).ok()?;
            if count == 0 {
                if status.is_some() {
                    return Some(output);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if output.len() + count > LIMIT {
                return None;
            }
            output.extend_from_slice(&buf[..count]);
        }
        None
    }

    fn stop(child: &mut Child) -> bool {
        // SAFETY: the child leads a new process group. Only that group is
        // signalled, including descendants that inherited the output pipe.
        let group = child.id() as libc::pid_t;
        for (signal, grace) in [(libc::SIGTERM, 1000), (libc::SIGKILL, 500)] {
            unsafe { libc::killpg(group, signal) };
            let deadline = Instant::now() + Duration::from_millis(grace);
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_)))
                    && unsafe { libc::killpg(group, 0) } == -1
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        false
    }

    fn parse(output: &[u8]) -> Option<Vars> {
        let text = String::from_utf8_lossy(output);
        let (_, records) = text.split_once(&format!("{START}\0"))?;
        let (frame, _) = records.split_once(&format!("{END}\0"))?;
        let vars: Vars = frame
            .split('\0')
            .filter_map(|record| {
                let (key, val) = record.split_once('=')?;
                (!key.is_empty()).then(|| (key.into(), val.into()))
            })
            .collect();
        value(&vars, "PATH")
            .is_some_and(|s| !s.is_empty())
            .then_some(vars)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::assistant::providers::double::script;
    use std::time::{Duration, Instant};

    fn fixture(body: &str) -> (tempfile::TempDir, Vars) {
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("fixture-shell");
        script(&shell, &format!("#!/bin/sh\n{body}\n"));
        let env = vec![
            ("SHELL".into(), shell.into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), dir.path().into()),
            ("BANNER".into(), "inherited".into()),
        ];
        (dir, env)
    }

    #[test]
    fn only_the_login_frame_survives_a_banner_and_an_inherited_pipe() {
        let (_dir, mut env) = fixture(
            r#"printf 'BANNER=before\n'
unset BANNER
export PATH=/login/bin
export MULTI='one=two
three'
/bin/sleep 10 &
/bin/sh -c "$2"
printf 'BANNER=after\n'"#,
        );
        env.push(("TERM".into(), "dumb".into()));
        let shell = ShellEnvironment::new(env);
        let start = Instant::now();
        let vars = shell.get();
        assert_eq!(value(vars, "PATH"), Some(OsStr::new("/login/bin")));
        assert_eq!(value(vars, "MULTI"), Some(OsStr::new("one=two\nthree")));
        assert_eq!(value(vars, "BANNER"), None);
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn terminals_skip_the_shell_and_failed_profiles_fall_back_once() {
        for (terminal, count) in [("xterm", 0), ("", 1)] {
            let (dir, mut env) = fixture(
                r#"printf x >> "$HOME/calls"
export PATH=/not-accepted
/bin/sh -c "$2"
exit 1"#,
            );
            env.push(("TERM".into(), terminal.into()));
            let shell = ShellEnvironment::new(env.clone());
            for _ in 0..2 {
                assert_eq!(shell.get(), &env);
            }
            assert_eq!(
                std::fs::read(dir.path().join("calls"))
                    .unwrap_or_default()
                    .len(),
                count
            );
        }
    }

    #[test]
    fn a_hung_profile_has_a_deadline_and_cannot_leave_a_running_shell() {
        // The profile hangs far longer than any slow machine needs to stop it.
        let (_dir, vars) = fixture("exec /bin/sleep 600");
        let start = Instant::now();
        let shell = unix::spawn(&vars).unwrap();
        let pid = shell.id() as libc::pid_t;
        assert!(unix::capture(shell, Duration::from_millis(300)).is_none());
        // chance-ok: tells stopping the shell from waiting ten minutes for it
        assert!(start.elapsed() < Duration::from_secs(60));
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }

    #[test]
    fn a_quit_ends_a_login_shell_that_is_still_being_asked() {
        let (dir, vars) = fixture(
            r#"echo $$ > "$HOME/new"; mv "$HOME/new" "$HOME/pid"
exec /bin/sleep 600"#,
        );
        let mut shell = ShellEnvironment::new(vars.clone());
        shell.limit = Duration::from_secs(600);
        let start = Instant::now();
        std::thread::scope(|scope| {
            let asking = scope.spawn(|| shell.get().clone());
            let pid: libc::pid_t = loop {
                if let Ok(pid) = std::fs::read_to_string(dir.path().join("pid")) {
                    break pid.trim().parse().unwrap();
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            shell.end();
            assert_eq!(asking.join().unwrap(), vars);
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        });
        // chance-ok: tells ending the shell from waiting ten minutes for it
        assert!(start.elapsed() < Duration::from_secs(60));
        // No shell starts after the quit.
        std::fs::remove_file(dir.path().join("pid")).unwrap();
        let late = ShellEnvironment::new(vars.clone());
        late.end();
        assert_eq!(late.get(), &vars);
        assert!(!dir.path().join("pid").exists());
    }

    #[test]
    fn incomplete_empty_and_oversized_captures_are_discarded() {
        for script in [
            r#"printf '__EVB_SHELL_ENV_START__\0PATH=/bin\0'"#,
            r#"export PATH=''; exec /bin/sh -c "$2""#,
            r#"/bin/dd if=/dev/zero bs=1024 count=1024; exec /bin/sh -c "$2""#,
        ] {
            let (_dir, env) = fixture(script);
            assert_eq!(ShellEnvironment::new(env.clone()).get(), &env);
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_uses_a_single_path_without_spawning_a_shell() {
    let shell = ShellEnvironment::new(vec![
        ("Path".into(), "bin".into()),
        ("PATH".into(), "preferred".into()),
    ]);
    assert_eq!(shell.get(), &vec![("PATH".into(), "preferred".into())]);
}
