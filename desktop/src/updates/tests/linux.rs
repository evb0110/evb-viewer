//! The app's half against real pipes and processes. `/bin/sh` stands in for
//! pkexec and for the user's half of the helper.
use super::*;
use crate::updates::linux::{Handoff, Linux, packaged};
use evb_updater::Identity;
use evb_updater::linux::Request;
use std::time::{Duration, Instant};

/// What the helper does first: the request line, then exactly the bytes.
const TAKE: &str = r#"
read -r request
printf '%s' "$request" > "$1/request"
head -c 22 > "$1/deb"
"#;

fn start(probe: &Probe, server: &Server, script: &str) -> Box<Updates> {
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
            relaunch: sh(
                "relaunch.sh",
                &format!(
                    r#"
if ! (: > "{}/handoff.lock") 2>/dev/null; then
    echo '{{"state":"refused","problem":"other","detail":"no lock"}}'
    exit 1
fi
echo '{{"state":"ready"}}'
cat > "$1/partial" && mv "$1/partial" "$1/answers"
"#,
                    probe.dir.display()
                ),
            ),
        }),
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
        let event = app.finish(job.run());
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
