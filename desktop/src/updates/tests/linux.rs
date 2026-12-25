//! The app's half against real pipes and processes. `/bin/sh` stands in for
//! pkexec and for the user's half of the helper.
use super::*;
use crate::updates::linux::{Handoff, Linux, packaged, send};
use evb_updater::Identity;
use evb_updater::linux::Request;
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
        handoff: Some(Handoff {
            install: sh("install.sh", script),
            relaunch: sh("relaunch.sh", relaunch),
            notices: Notices::default(),
        }),
        installing: || false,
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

fn eventually(what: &str, done: impl Fn() -> bool) {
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
    let prepared = preserved(&mut app, ticket).run();
    let root = probe.root.path();
    assert_eq!(fs::read(root.join("deb")).unwrap(), BYTES);
    let request: Request =
        serde_json::from_slice(&fs::read(root.join("request")).unwrap()).unwrap();
    assert_eq!(request.tag, format!("v{VERSION}"));
    assert_eq!(request.size, BYTES.len() as u64);
    assert_eq!(request.cohort.as_deref(), Some(COHORT));
    assert!(!root.join("answers").exists());

    assert_eq!(app.finish(prepared), Event::Exit);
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
    let prepared = preserved(&mut app, ticket).run();
    assert!(app.cancel_install());
    assert_eq!(app.finish(prepared), Event::Stale);
    let root = probe.root.path();
    ended(&probe);
    assert_eq!(fs::read(root.join("commit")).unwrap(), b"");
    // A living waiter would write this right after the installer's end.
    std::thread::sleep(Duration::from_millis(300));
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
        let prepared = preserved(&mut app, ticket).run();
        let root = probe.root.path();
        if reason.ends_with("gone") {
            eventually("the waiter stayed", || {
                !lock_held(&probe.dir.join("handoff.lock"))
            });
        }
        let event = app.finish(prepared);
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

/// Root's half cannot be killed. While it is busy with dpkg it reads nothing,
/// and the closed pipe is all that tells it.
#[test]
fn cancelling_lets_go_of_an_installer_that_does_not_read() {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut installer = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = installer.stdin.take().unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let asked = cancelled.clone();
    let more_than_fits = std::io::repeat(0).take(4 * 1024 * 1024);
    let sending =
        std::thread::spawn(move || send(pipe, more_than_fits, || asked.load(Ordering::Relaxed)));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!sending.is_finished());
    cancelled.store(true, Ordering::Relaxed);
    eventually("the pipe stayed open", || sending.is_finished());
    assert!(sending.join().unwrap().is_err());
    installer.kill().unwrap();
    installer.wait().unwrap();
}

/// The waiter gave up, and a person opens the app while the package is still
/// being replaced.
#[test]
fn no_app_starts_until_the_installation_has_ended() {
    let probe = Probe::new();
    fs::create_dir_all(&probe.dir).unwrap();
    let result = probe.dir.join("handoff-result.json");
    let unanswered = format!("{{\"tag\":\"v{VERSION}\"}}\n\n");
    fs::write(&result, &unanswered).unwrap();
    let lock = probe.dir.join("handoff.lock");
    let boot = fs::read("/proc/sys/kernel/random/boot_id").unwrap();
    fs::write(&lock, &boot).unwrap();
    let at = |installing: fn() -> bool| Linux {
        dir: probe.dir.clone(),
        handoff: None,
        installing,
        steps: probe.dir.join("steps"),
    };
    let (old, new) = (release("0.1.630"), release(VERSION));

    // Whatever the marker says, and how often it is tried.
    let server = feed();
    let start = |installing: fn() -> bool| {
        Updates::assemble(
            admit(Some("direct"), Some(old.clone())),
            probe.settings(),
            || updater(&server),
            || Ok(Arc::new(at(installing))),
        )
    };
    let _commit = probe.store().commit_install(VERSION).unwrap();
    for _ in 0..2 {
        assert!(matches!(start(|| true), Launch::StillInstalling));
    }
    assert_eq!(probe.store().legacy_marker().unwrap().startup_attempts, 0.0);
    assert_eq!(fs::read_to_string(&result).unwrap(), unanswered);
    // The end of the session can end the waiter before it keeps a result.
    let partial = probe.dir.join("handoff-result.json.partial");
    fs::rename(&result, &partial).unwrap();
    assert!(matches!(start(|| true), Launch::StillInstalling));
    fs::rename(&partial, &result).unwrap();
    // It has ended with the computer, even if systemd never says so.
    fs::write(&lock, "an earlier boot\n").unwrap();
    assert!(!at(|| true).still_installing());
    fs::write(&lock, &boot).unwrap();

    let done = at(|| false);
    assert!(!done.still_installing());
    let receipt = done.recover(&old).unwrap().unwrap();
    assert_eq!(receipt.0.problem(), Some(Problem::Other));
    assert_eq!(receipt.1, Some(new.clone()));
    assert_eq!(done.recover(&old).unwrap(), None);

    // The version that was asked for runs, so the lost answer means nothing.
    fs::write(&result, &unanswered).unwrap();
    assert_eq!(
        done.recover(&new).unwrap().unwrap().0,
        PreviousHandoff::Linux(Reply::Installed)
    );

    // Without a result only the lock says that the waiter still works.
    let lock = File::create(&lock).unwrap();
    lock.try_lock().unwrap();
    assert!(done.still_installing());
}

/// Neither a systemd that never answers nor a waiter that hangs keeps the app
/// closed for good.
#[test]
fn work_that_stands_still_does_not_keep_the_app_closed() {
    let (probe, server) = (Probe::new(), feed());
    fs::create_dir_all(&probe.dir).unwrap();
    let lock = probe.dir.join("handoff.lock");
    let steps = probe.dir.join("steps");
    let start = |installing: fn() -> bool| {
        Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
            probe.settings(),
            || updater(&server),
            || {
                Ok(Arc::new(Linux {
                    dir: probe.dir.clone(),
                    handoff: None,
                    installing,
                    steps: steps.clone(),
                }))
            },
        )
    };
    let age = |path: &Path, minutes: u64| {
        let at = std::time::SystemTime::now() - Duration::from_secs(minutes * 60);
        File::open(path).unwrap().set_modified(at).unwrap();
    };
    let says_so = |launch| {
        let Launch::Run(app) = launch else {
            panic!("the app stays closed");
        };
        let report = app.startup_report().unwrap();
        report.previous_handoff.as_ref().unwrap().problem() == Some(Problem::RestartComputer)
    };
    let boot = fs::read("/proc/sys/kernel/random/boot_id").unwrap();
    fs::write(&lock, boot).unwrap();
    let result = probe.dir.join("handoff-result.json");
    fs::write(&result, format!("{{\"tag\":\"v{VERSION}\"}}\n\n")).unwrap();
    fs::create_dir(&steps).unwrap();

    // dpkg still moves on, however long ago it was started.
    age(&lock, 70);
    assert!(matches!(start(|| true), Launch::StillInstalling));
    age(&steps, 50);
    assert!(matches!(start(|| true), Launch::StillInstalling));
    age(&steps, 70);
    let _commit = probe.store().commit_install(VERSION).unwrap();
    assert!(says_so(start(|| true)));
    assert!(!probe.store().legacy_marker_path().exists());

    let held = File::options().write(true).open(&lock).unwrap();
    held.try_lock().unwrap();
    assert!(says_so(start(|| false)));
    age(&lock, 1);
    assert!(matches!(start(|| false), Launch::StillInstalling));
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
