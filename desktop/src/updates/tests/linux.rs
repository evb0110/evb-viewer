//! The app's half against real pipes and processes. `/bin/sh` stands in for
//! pkexec and for the user's half of the helper.
use super::*;
use crate::updates::linux::{Handoff, Linux, from_package, packaged, packaged_helper, send};
use evb_updater::Identity;
use evb_updater::linux::{Request, Work};
use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, Instant};

/// What the helper does first: the request line, then exactly the bytes.
const TAKE: &str = r#"
read -r request
printf '%s' "$request" > "$1/request"
head -c 22 > "$1/deb"
"#;

/// What the user's half does first.
const HOLD: &str = r#"
if ! (: > "$1/staging/handoff.lock") 2>/dev/null; then
    echo '{"state":"refused","problem":"other","detail":"no lock"}'
    exit 1
fi
exec 9> "$1/staging/handoff.lock"
flock -n 9 || exit 1
echo '{"state":"ready"}'
"#;
/// And what it does with the installer's answers.
const RELAUNCH: &str = r#"
read -r word
[ "$word" = '{"state":"committed"}' ] || exit 1
echo "$word"
cat > "$1/partial" && mv "$1/partial" "$1/answers"
"#;

fn start(probe: &Probe, server: &Server, script: &str) -> Box<Updates> {
    start_with(probe, server, script, &format!("{HOLD}{RELAUNCH}"))
}

fn start_with(probe: &Probe, server: &Server, script: &str, relaunch: &str) -> Box<Updates> {
    let root = probe.root.path();
    let sh = |name: &str, script: &str| {
        let path = root.join(name);
        fs::write(&path, script).unwrap();
        vec!["/bin/sh".into(), path.into(), root.into()]
    };
    let installer = Arc::new(Linux {
        dir: probe.dir.clone(),
        packaged: true,
        handoff: Some(Handoff {
            install: sh("install.sh", script),
            relaunch: sh("relaunch.sh", relaunch),
            notices: Notices::default(),
        }),
        work: || Work::Ended,
        complete: || None,
        steps: probe.dir.join("steps"),
    });
    let launch = Updates::assemble(
        admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
        probe.settings(),
        || updater(server),
        || Ok(installer),
    );
    let Launch::Run(mut app) = launch else {
        panic!("unexpected yield")
    };
    ready(&mut app);
    app
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn every_refusal_keeps_the_running_version_and_its_reason() {
    assert_eq!(BYTES.len(), 22);
    let pkexec = |text: &str, code: u8| {
        format!("echo 'Error executing command as another user: {text}' >&2\nexit {code}\n")
    };
    let helper = |problem: &str| {
        format!(
            "{TAKE}echo '{}'\n",
            serde_json::json!({"state": "refused", "problem": problem, "detail": "x"})
        )
    };
    for (script, expected) in [
        (
            pkexec("Request dismissed", 126),
            Some(Problem::NotAuthorized),
        ),
        (pkexec("Not authorized", 127), Some(Problem::NotAuthorized)),
        (
            pkexec("No authentication agent found.", 127),
            Some(Problem::NoPasswordDialog),
        ),
        (
            // Something it left behind holds its pipe.
            format!("sleep 60 >&- &\n{}", pkexec("Not authorized", 127)),
            Some(Problem::NotAuthorized),
        ),
        // It says no more, but does not end.
        ("exec >&-\nexec sleep 60\n".into(), None),
        (helper("busy"), Some(Problem::Busy)),
        (helper("dependencies"), Some(Problem::Dependencies)),
        (helper("no-space"), Some(Problem::NoSpace)),
        (helper("network"), Some(Problem::Network)),
        (helper("other"), None),
        ("exit 127\n".into(), None),
        (format!("{TAKE}echo nonsense\n"), None),
    ] {
        let (probe, server) = (Probe::new(), feed());
        let mut app = start(&probe, &server, &script);
        let ticket = app.begin_install().unwrap();
        let job = preserved(&mut app, ticket);
        let asked = Instant::now();
        let event = app.finish(job.run());
        assert!(asked.elapsed() < Duration::from_secs(30), "{script}");
        match expected {
            Some(expected) => {
                assert!(
                    matches!(&event, Event::InstallBlocked(problem, _) if *problem == expected),
                    "{script}: {event:?}"
                );
                assert_eq!(app.state(), &State::Ready(release(VERSION)));
            }
            None => assert!(
                matches!(event, Event::InstallFailed(_)),
                "{script}: {event:?}"
            ),
        }
        assert!(app.accepts_mutations());
        probe.uncharged();
    }
}

#[test]
fn the_helper_gets_the_bytes_then_one_word_and_its_answer_outlives_the_app() {
    let (probe, server) = (Probe::new(), feed());
    let script = format!(
        r#"{TAKE}
echo '{{"state":"ready"}}'
head -c 7 > "$1/commit"
echo '{{"state":"committed"}}'
echo '{{"state":"installed"}}'
"#
    );
    let mut app = start(&probe, &server, &script);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    let root = probe.root.path();
    assert_eq!(fs::read(root.join("deb")).unwrap(), BYTES);
    let request: Request =
        serde_json::from_slice(&fs::read(root.join("request")).unwrap()).unwrap();
    assert_eq!(request.tag, format!("v{VERSION}"));
    assert_eq!(request.size, BYTES.len() as u64);
    assert_eq!(request.cohort.as_deref(), Some(COHORT));
    assert!(!root.join("answers").exists());

    app.authorize(decision);
    assert_eq!(app.finish(worker.join().unwrap()), Event::Exit);
    assert_eq!(
        probe.store().legacy_marker().unwrap().pending_version,
        VERSION
    );
    eventually("no answer was kept", || root.join("answers").exists());
    assert_eq!(fs::read(root.join("commit")).unwrap(), b"commit\n");
    assert_eq!(
        fs::read_to_string(root.join("answers")).unwrap(),
        "{\"state\":\"installed\"}\n"
    );
}

/// Closing the app would then leave the user without it and without a reason.
#[test]
fn a_cache_that_cannot_be_written_stops_the_install_before_the_commit() {
    let (probe, server) = (Probe::new(), feed());
    let dir = probe.dir.display();
    // After the recheck, so that only the waiter meets it.
    let script = format!(
        r#"{TAKE}
echo $$ > "$1/pid"
: > "$1/commit"
chmod 555 "{dir}"
echo '{{"state":"ready"}}'
head -c 7 >> "$1/commit"
"#
    );
    let mut app = start(&probe, &server, &script);
    let ticket = app.begin_install().unwrap();
    let prepared = preserved(&mut app, ticket).run();
    // So that the folder can be removed after the test.
    let writable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs::set_permissions(&probe.dir, writable).unwrap();
    let event = app.finish(prepared);
    assert!(
        matches!(&event, Event::InstallFailed(reason) if reason == "no lock"),
        "{event:?}"
    );
    assert!(app.accepts_mutations());
    probe.uncharged();
    let root = probe.root.path();
    ended(&probe);
    assert_eq!(fs::read(root.join("commit")).unwrap(), b"");
    assert!(!root.join("answers").exists());
}

#[test]
fn a_prepared_install_that_is_cancelled_opens_no_second_app() {
    let (probe, server) = (Probe::new(), feed());
    let script = format!(
        r#"{TAKE}
echo $$ > "$1/pid"
: > "$1/commit"
echo '{{"state":"ready"}}'
head -c 7 >> "$1/commit"
"#
    );
    let mut app = start(&probe, &server, &script);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    assert!(app.cancel_install());
    app.authorize(decision);
    assert_eq!(app.finish(worker.join().unwrap()), Event::Stale);
    let root = probe.root.path();
    ended(&probe);
    assert_eq!(fs::read(root.join("commit")).unwrap(), b"");
    // A living waiter would still hold the handoff lock and write answers after the installer ends.
    eventually("the waiter stayed", || {
        !lock_held(&probe.dir.join("handoff.lock"))
    });
    assert!(!root.join("answers").exists());
    probe.uncharged();
}

/// The waiter was ready once. That says nothing about the moment of the commit.
#[test]
fn a_waiter_that_is_gone_keeps_the_app_open_and_the_install_away() {
    // Root's half cannot be killed, so its stand-in leaves the shell that is.
    let script = format!(
        r#"{TAKE}
echo '{{"state":"ready"}}'
exec 3<&0
(
    head -c 7 > "$1/commit"
    [ "$(cat "$1/commit")" != commit ] || echo '{{"state":"committed"}}'
    cat > "$1/rest"
    mv "$1/rest" "$1/end"
) <&3 3<&- 2>/dev/null &
exec 3<&-
wait
"#
    );
    for (relaunch, reason, commit, end) in [
        (
            // Ended after it said that it was ready.
            format!("{HOLD}exit 0\n"),
            "the restart helper is gone",
            &b"\n"[..],
            &b""[..],
        ),
        (
            // Lives, but without the lock.
            "echo '{\"state\":\"ready\"}'\nread -r word\n".into(),
            "the restart helper is gone",
            &b"\n"[..],
            &b""[..],
        ),
        (
            // Ends with the commit on its way: the word is taken back.
            format!("{HOLD}read -r word\nexit 0\n"),
            "the restart helper did not confirm the install",
            &b"commit\n"[..],
            &b"\n"[..],
        ),
    ] {
        let (probe, server) = (Probe::new(), feed());
        let mut app = start_with(&probe, &server, &script, &relaunch);
        let ticket = app.begin_install().unwrap();
        let (decision, worker) = waiting(preserved(&mut app, ticket));
        let root = probe.root.path();
        if reason.ends_with("gone") {
            eventually("the waiter stayed", || {
                !lock_held(&probe.dir.join("handoff.lock"))
            });
        }
        app.authorize(decision);
        let event = app.finish(worker.join().unwrap());
        assert!(
            matches!(&event, Event::InstallFailed(said) if said == reason),
            "{event:?}"
        );
        assert!(app.accepts_mutations());
        probe.uncharged();
        eventually("the installer still waits", || root.join("end").exists());
        assert_eq!(fs::read(root.join("commit")).unwrap(), commit);
        assert_eq!(fs::read(root.join("end")).unwrap(), end);
        assert!(!root.join("answers").exists());
    }
}

/// The stand-in for the root installer ends when the app lets go of it.
fn ended(probe: &Probe) {
    let pid = fs::read_to_string(probe.root.path().join("pid")).unwrap();
    let process = Path::new("/proc").join(pid.trim());
    eventually("the installer still waits", || !process.exists());
}

#[test]
fn cancelling_ends_the_password_dialog_and_never_commits() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = start(&probe, &server, "echo $$ > \"$1/pid\"\nexec sleep 60\n");
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    let worker = std::thread::spawn(move || job.run());
    let pid = probe.root.path().join("pid");
    eventually("the dialog did not open", || {
        fs::read_to_string(&pid).is_ok_and(|pid| pid.ends_with('\n'))
    });
    assert!(app.cancel_install());
    assert_eq!(app.finish(worker.join().unwrap()), Event::Stale);
    let process = Path::new("/proc").join(fs::read_to_string(&pid).unwrap().trim());
    eventually("the dialog stayed", || !process.exists());
    probe.uncharged();
}

#[test]
fn a_shortened_package_closes_the_pipe_without_waiting_for_cancel() {
    use std::io::Read as _;
    use std::process::{Command, Stdio};

    let deb = tempfile::tempfile().unwrap();
    deb.set_len(4096).unwrap();
    let size = deb.metadata().unwrap().len();
    deb.set_len(17).unwrap();
    let mut helper = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = helper.stdin.take().unwrap();
    let result = send(pipe, deb.take(size), || false);
    // Keep the sender result alive just as the app does until Ready.
    eventually("the helper never saw EOF", || {
        helper.try_wait().unwrap().is_some()
    });
    let output = helper.wait_with_output().unwrap();
    assert_eq!(output.stdout, vec![0; 17]);
    assert_eq!(
        result.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

/// Root's half cannot be killed. While it is busy with dpkg it reads nothing,
/// and the closed pipe is all that tells it.
#[test]
fn cancelling_lets_go_of_an_installer_that_does_not_read() {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    struct CountingReader<R> {
        inner: R,
        reads: Arc<AtomicUsize>,
    }
    impl<R: std::io::Read> std::io::Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let count = self.inner.read(buf)?;
            self.reads.fetch_add(1, Ordering::AcqRel);
            Ok(count)
        }
    }
    let mut installer = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = installer.stdin.take().unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let asked = cancelled.clone();
    let reads = Arc::new(AtomicUsize::new(0));
    let seen_reads = reads.clone();
    let (stalled_tx, stalled_rx) = mpsc::channel();
    let last_reads = AtomicUsize::new(usize::MAX);
    let stalled_once = AtomicBool::new(false);
    let more_than_fits = CountingReader {
        inner: std::io::repeat(0),
        reads,
    };
    let sending = std::thread::spawn(move || {
        send(pipe, more_than_fits.take(4 * 1024 * 1024), || {
            let current = seen_reads.load(Ordering::Acquire);
            if current > 0
                && last_reads.swap(current, Ordering::AcqRel) == current
                && !stalled_once.swap(true, Ordering::AcqRel)
            {
                let _ = stalled_tx.send(());
            }
            asked.load(Ordering::Relaxed)
        })
    });
    stalled_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("send never blocked on the full pipe");
    assert!(!sending.is_finished());
    cancelled.store(true, Ordering::Relaxed);
    eventually("the pipe stayed open", || sending.is_finished());
    assert!(sending.join().unwrap().is_err());
    installer.kill().unwrap();
    installer.wait().unwrap();
}

/// Whether dpkg has finished with the package.
type Complete = fn() -> Option<bool>;

/// One user's app, with what the system says about the package.
struct Desk {
    probe: Arc<Probe>,
    server: Server,
}

impl Desk {
    fn new() -> Self {
        let probe = Probe::new();
        fs::create_dir_all(&probe.dir).unwrap();
        fs::create_dir(probe.root.path().join("steps")).unwrap();
        Self {
            probe,
            server: feed(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.probe.dir.join(name)
    }

    /// What a waiter leaves that never heard an answer.
    fn unanswered(&self) {
        let text = format!("{{\"tag\":\"v{VERSION}\"}}\n\n");
        fs::write(self.path("handoff-result.json"), text).unwrap();
    }

    /// dpkg last did something, and a waiter last wrote, so many minutes ago.
    fn quiet_for(&self, minutes: u64) {
        let at = std::time::SystemTime::now() - Duration::from_secs(minutes * 60);
        for path in [
            self.probe.root.path().join("steps"),
            self.path("handoff-result.json"),
            self.path("handoff-result.json.partial"),
        ] {
            if let Ok(file) = File::open(path) {
                file.set_modified(at).unwrap();
            }
        }
    }

    fn start(&self, version: &str, work: fn() -> Work, complete: Complete) -> Launch {
        self.start_as(version, true, work, complete)
    }

    fn start_as(
        &self,
        version: &str,
        packaged: bool,
        work: fn() -> Work,
        complete: Complete,
    ) -> Launch {
        Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version(version)),
            self.probe.settings(),
            || updater(&self.server),
            || {
                Ok(Arc::new(Linux {
                    dir: self.probe.dir.clone(),
                    packaged,
                    handoff: None,
                    work,
                    complete,
                    steps: self.probe.root.path().join("steps"),
                }))
            },
        )
    }

    fn waits(&self, work: fn() -> Work) -> bool {
        matches!(
            self.start(OLD, work, || Some(true)),
            Launch::StillInstalling
        )
    }
}

const OLD: &str = "0.1.630";

/// What the app that starts says about the last installation. `None` when it
/// says nothing against the version that runs.
fn says(launch: Launch) -> Option<Problem> {
    let Launch::Run(app) = launch else {
        panic!("the app stays closed");
    };
    let report = app.startup_report().unwrap();
    report.previous_handoff.as_ref()?.problem()
}

/// The package is one for the whole system. The other user has neither the lock
/// nor a trace of the update.
#[test]
fn nobody_starts_into_a_package_that_is_being_replaced() {
    let (one, other) = (Desk::new(), Desk::new());
    one.unanswered();
    let _commit = one.probe.store().commit_install(VERSION).unwrap();
    // However often it is tried, and however long ago dpkg recorded a step.
    for minutes in [0, 50, 300] {
        one.quiet_for(minutes);
        other.quiet_for(minutes);
        assert!(one.waits(|| Work::Running), "{minutes}");
        assert!(other.waits(|| Work::Running), "{minutes}");
    }
    let marker = one.probe.store().legacy_marker().unwrap();
    assert_eq!(marker.startup_attempts, 0.0);
    assert!(one.path("handoff-result.json").exists());

    let ended = |desk: &Desk| says(desk.start(OLD, || Work::Ended, || Some(true)));
    assert_eq!(ended(&other), None);
    // A start that cannot be recorded has told nobody, so the next one still can.
    let profile = |mode| {
        fs::set_permissions(one.probe.root.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    profile(0o500);
    let Launch::Run(app) = one.start(OLD, || Work::Ended, || Some(true)) else {
        panic!("the app stays closed");
    };
    profile(0o700);
    assert!(matches!(app.state(), State::Disabled(Disabled::Health(_))));
    assert_eq!(ended(&one), Some(Problem::Other));
    assert_eq!(ended(&one), None);
}

/// Neither a systemd that never answers nor a waiter that hangs keeps the app
/// closed for good.
#[test]
fn work_of_which_nothing_is_known_holds_its_own_user_for_a_while() {
    let unknown = || Work::Unknown;
    let other = Desk::new();
    assert_eq!(says(other.start(OLD, unknown, || None)), None);

    let one = Desk::new();
    one.unanswered();
    assert!(one.waits(unknown));
    one.quiet_for(50);
    assert!(one.waits(unknown));
    one.quiet_for(70);
    let _commit = one.probe.store().commit_install(VERSION).unwrap();
    // Not even the version that was asked for makes it an installed one.
    let problem = says(one.start(VERSION, unknown, || Some(true)));
    assert_eq!(problem, Some(Problem::RestartComputer));
    assert!(!one.probe.store().legacy_marker_path().exists());
    assert!(!one.waits(unknown));

    // The end of the session can end the waiter before it keeps a result.
    let partial = one.path("handoff-result.json.partial");
    fs::write(&partial, "\n").unwrap();
    assert!(one.waits(unknown));
    assert!(!one.waits(|| Work::Ended));
    assert!(!partial.exists());

    // Only the lock says that the waiter still works.
    fs::write(&partial, "\n").unwrap();
    let held = File::create(one.path("handoff.lock")).unwrap();
    held.try_lock().unwrap();
    assert!(one.waits(|| Work::Ended));
    one.quiet_for(70);
    let problem = says(one.start(OLD, || Work::Ended, || Some(true)));
    assert_eq!(problem, Some(Problem::RestartComputer));
    assert!(partial.exists());
}

/// dpkg puts the new app in place before it has set up the package.
#[test]
fn a_version_that_runs_counts_as_installed_once_dpkg_has_finished() {
    let ended = || Work::Ended;
    let cases: [(Complete, Option<Problem>); 3] = [
        (|| Some(true), None),
        (|| Some(false), Some(Problem::Incomplete)),
        (|| None, Some(Problem::Other)),
    ];
    for (complete, problem) in cases {
        let desk = Desk::new();
        desk.unanswered();
        let _commit = desk.probe.store().commit_install(VERSION).unwrap();
        let Launch::Run(app) = desk.start(VERSION, ended, complete) else {
            panic!("the app stays closed");
        };
        let report = app.startup_report().unwrap();
        let previous = report.previous_handoff.as_ref().unwrap();
        assert_eq!(previous.problem(), problem);
        // The marker says nothing else.
        let applied = report
            .legacy
            .as_ref()
            .is_some_and(|legacy| legacy.installation_applied);
        assert_eq!(applied, problem.is_none(), "{problem:?}");
    }

    // A later version came another way.
    let desk = Desk::new();
    desk.unanswered();
    assert_eq!(says(desk.start(NEWER, ended, || Some(true))), None);

    // Another user, who has no trace of the update, starts too.
    let started = Desk::new().start(VERSION, ended, || Some(false));
    assert!(matches!(started, Launch::Run(_)));

    // A session that ended took the waiter and its result with it.
    let desk = Desk::new();
    let cut_off = |complete| {
        fs::write(desk.path("handoff-result.json.partial"), "\n").unwrap();
        says(desk.start(VERSION, ended, complete))
    };
    assert_eq!(cut_off(|| Some(false)), Some(Problem::Incomplete));
    assert_eq!(cut_off(|| Some(true)), None);
}

#[test]
fn a_manual_package_install_is_not_interrupted_while_apt_or_dpkg_holds_its_lock() {
    let desk = Desk::new();
    let report = || says(desk.start(VERSION, || Work::Ended, || Some(false)));
    for name in ["lock", "lock-frontend"] {
        let path = desk.probe.root.path().join(name);
        let lock = File::create(&path).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(report(), None, "{name} is held");
        lock.unlock().unwrap();
        drop(lock);
        // A parallel test can fork a child while the lock is held, keeping the
        // inherited descriptor in `/proc/locks` until exec; wait briefly for it to clear.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut after = report();
        while after.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            after = report();
        }
        assert_eq!(after, Some(Problem::Incomplete), "{name} is idle");
    }
}

/// A power cut during a manual `.deb` installation leaves no native handoff
/// record or traces, yet a positively identified packaged copy still warns.
#[test]
fn an_interrupted_manual_package_install_is_reported_without_a_handoff_record() {
    let ended = || Work::Ended;
    assert_eq!(
        says(Desk::new().start_as(VERSION, true, ended, || Some(false))),
        Some(Problem::Incomplete)
    );

    let desk = Desk::new();
    let _commit = desk.probe.store().commit_install(VERSION).unwrap();
    let Launch::Run(app) = desk.start_as(VERSION, true, ended, || Some(false)) else {
        panic!("the app stays closed");
    };
    let report = app.startup_report().unwrap();
    let previous = report.previous_handoff.as_ref().unwrap();
    assert_eq!(previous.problem(), Some(Problem::Incomplete));
    assert!(!desk.probe.store().legacy_marker_path().exists());

    // Complete or unknown dpkg status reports nothing without a handoff trace.
    assert_eq!(
        says(Desk::new().start_as(VERSION, true, ended, || Some(true))),
        None
    );
    assert_eq!(
        says(Desk::new().start_as(VERSION, true, ended, || None)),
        None
    );

    // An unpacked copy that did not come from our package does not warn.
    assert_eq!(
        says(Desk::new().start_as(VERSION, false, ended, || Some(false))),
        None
    );
}

#[test]
fn only_somebody_elses_lock_counts_as_held() {
    use std::fs::TryLockError;
    use std::os::unix::fs::PermissionsExt as _;
    for refused in [libc::EBADF, libc::EACCES, libc::ENOLCK, libc::ENOTSUP] {
        let error = std::io::Error::from_raw_os_error(refused);
        assert!(!is_held(&TryLockError::Error(error)), "{refused}");
    }
    assert!(is_held(&TryLockError::WouldBlock));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("handoff.lock");
    assert!(!lock_held(&path));
    fs::create_dir(&path).unwrap();
    assert!(!lock_held(&path));
    fs::remove_dir(&path).unwrap();

    let holder = File::create(&path).unwrap();
    let mode = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    assert!(!lock_held(&path));
    // On a local disk, whoever may only read the file still sees that it is held.
    mode(0o400);
    assert!(!lock_held(&path));
    holder.try_lock().unwrap();
    assert!(lock_held(&path));
    mode(0o600);
    assert!(lock_held(&path));
    holder.unlock().unwrap();
    drop(holder);
    assert!(!lock_held(&path));
}

#[test]
fn only_the_installed_package_updates_itself() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let identity = Identity::Stable;
    let exe = root.join("opt/EVB Viewer/evb-viewer");
    let list = root.join("var/lib/dpkg/info/evb-viewer.list");
    let files = [
        exe.clone(),
        exe.with_file_name("evb-update-helper"),
        root.join("usr/share/polkit-1/actions/com.evb.viewer.update.policy"),
        root.join("usr/bin/pkexec"),
        list.clone(),
    ];
    for file in &files {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "/opt\n/opt/EVB Viewer/evb-viewer\n").unwrap();
    }
    assert!(from_package(identity, &exe, root));
    assert!(!packaged(identity, &exe, root), "without systemd");
    fs::create_dir_all(root.join("run/systemd/system")).unwrap();
    assert!(packaged(identity, &exe, root));
    assert!(!packaged(Identity::Next, &exe, root));
    assert!(!packaged(identity, &root.join("copy/evb-viewer"), root));
    for file in &files[1..] {
        let kept = fs::read(file).unwrap();
        fs::remove_file(file).unwrap();
        assert!(!packaged(identity, &exe, root), "without {file:?}");
        fs::write(file, kept).unwrap();
    }
    fs::write(&list, "/opt/EVB Viewer/other\n").unwrap();
    assert!(!packaged(identity, &exe, root));
}

#[test]
fn a_symlinked_opt_still_counts_as_our_installed_package() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let identity = Identity::Stable;
    let real_opt = root.join("real-opt");
    let exe = real_opt.join("EVB Viewer/evb-viewer");
    let helper = exe.with_file_name("evb-update-helper");
    let list = root.join("var/lib/dpkg/info/evb-viewer.list");
    for file in [
        exe.clone(),
        helper.clone(),
        root.join("usr/share/polkit-1/actions/com.evb.viewer.update.policy"),
        root.join("usr/bin/pkexec"),
        list.clone(),
    ] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "/opt\n/opt/EVB Viewer/evb-viewer\n").unwrap();
    }
    std::os::unix::fs::symlink(&real_opt, root.join("opt")).unwrap();
    fs::create_dir_all(root.join("run/systemd/system")).unwrap();

    // `current_exe()` resolves through `/opt` to `real-opt`, yet the binary is
    // the exact same file by device/inode.
    assert!(from_package(identity, &exe, root));
    assert!(packaged(identity, &exe, root));
    assert_eq!(
        packaged_helper(identity),
        Path::new("/opt/EVB Viewer/evb-update-helper")
    );

    // dpkg replaces directory entries. A tree of hard links would keep the
    // old version even though both files have the same inodes today.
    let linked = root.join("linked/evb-viewer");
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    fs::hard_link(&exe, &linked).unwrap();
    fs::hard_link(&helper, linked.with_file_name("evb-update-helper")).unwrap();
    assert!(!from_package(identity, &linked, root));
    assert!(!packaged(identity, &linked, root));

    // A separate copy with identical contents still has a different inode.
    let copy = root.join("copy/evb-viewer");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::copy(&exe, &copy).unwrap();
    fs::copy(&helper, copy.with_file_name("evb-update-helper")).unwrap();
    assert!(!from_package(identity, &copy, root));
    assert!(!packaged(identity, &copy, root));
}

#[gpui::test]
fn a_second_window_accepts_input_during_linux_confirmation(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, InteractiveElement, IntoElement, Render, Styled, Window, div, point, px};
    struct Button(bool);
    impl Render for Button {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|button, _, _, _| button.0 = true),
            )
        }
    }
    let _first = cx.add_window(|_, _| Button(false));
    let (button, window) = cx.add_window_view(|_, _| Button(false));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let (probe, server) = (Probe::new(), feed());
    let script = format!(
        r#"{TAKE}
echo '{{"state":"ready"}}'
head -c 7 > "$1/commit"
while [ ! -e "$1/confirm" ]; do sleep 0.01; done
echo '{{"state":"committed"}}'
echo '{{"state":"installed"}}'
"#
    );
    let mut app = start(&probe, &server, &script);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    app.authorize(decision);
    let root = probe.root.path();
    eventually("no commit", || {
        fs::read(root.join("commit")).is_ok_and(|s| s == b"commit\n")
    });
    assert!(!app.cancel_install() && !app.accepts_mutations());
    assert!(matches!(app.state(), State::Rechecking(_)));
    window.simulate_click(point(px(10.), px(10.)), gpui::Modifiers::none());
    assert!(window.read(|cx| button.read(cx).0));
    assert!(!worker.is_finished());
    fs::write(root.join("confirm"), "").unwrap();
    assert_eq!(app.finish(worker.join().unwrap()), Event::Exit);
    assert!(matches!(app.state(), State::Exiting(_)));
    eventually("no installer answer", || root.join("answers").exists());
}

#[test]
fn committed_shutdown_waits_for_linux_acceptance_or_refusal_until_its_deadline() {
    use futures::FutureExt;
    for (accept, expired) in [(true, false), (false, false), (true, true)] {
        let (probe, server) = (Probe::new(), feed());
        let root = probe.root.path();
        let reply = if accept { "committed" } else { "refused" };
        let script = format!(
            r#"{TAKE}
echo '{{"state":"ready"}}'
head -c 7 > "$1/commit"
while [ ! -e "$1/answer" ]; do sleep 0.01; done
echo '{{"state":"{reply}"}}'
echo '{{"state":"installed"}}'
"#
        );
        let mut app = start(&probe, &server, &script);
        let ticket = app.begin_install().unwrap();
        let (decision, worker) = waiting(preserved(&mut app, ticket));
        app.authorize(decision);
        eventually("no commit", || {
            fs::read(root.join("commit")).is_ok_and(|s| s == b"commit\n")
        });
        let settlement = app.begin_shutdown().expect("approved handoff");
        let (expire, deadline) = futures::channel::oneshot::channel::<()>();
        let mut wait = Box::pin(settlement.wait(deadline.map(|_| ())));
        assert!(wait.as_mut().now_or_never().is_none());
        assert!(!app.cancel_install() && !app.accepts_mutations());
        if expired {
            expire.send(()).unwrap();
            assert_eq!(wait.as_mut().now_or_never(), Some(None));
            assert_eq!(
                probe.store().legacy_marker().unwrap().pending_version,
                VERSION
            );
            assert!(matches!(app.state(), State::Rechecking(_)));
        }
        fs::write(root.join("answer"), "").unwrap();
        let completion = worker.join().unwrap();
        if !expired {
            assert!(
                wait.as_mut().now_or_never().is_none(),
                "the owner has not settled"
            );
        }
        let event = app.finish(completion);
        if !expired {
            assert_eq!(wait.now_or_never(), Some(Some(accept)));
        }
        if accept {
            assert_eq!(event, Event::Exit);
            assert_eq!(
                probe.store().legacy_marker().unwrap().pending_version,
                VERSION
            );
            eventually("no answer", || root.join("answers").exists());
        } else {
            assert!(matches!(event, Event::InstallFailed(_)), "{event:?}");
            probe.uncharged();
        }
        assert!(app.begin_shutdown().is_none());
    }
}
