//! The root half of a Linux install against the same private release server.
//! dpkg and apt are a recording; nothing here runs as root.
use super::*;
use evb_updater::linux::{COMMIT, Fields, Installed, Packages, Reply, Request, Site, serve};
use std::cell::{Cell, RefCell};

const PACKAGE: &str = "evb-viewer-next";
const OLD: &str = "0.1.631~nightly.20261219.1";
const NEW: &str = "0.1.631~nightly.20261220.2";

fn complete(version: &str) -> Installed {
    Installed {
        version: version.into(),
        complete: true,
    }
}

struct Dpkg {
    installed: RefCell<Option<Installed>>,
    /// A busy or interrupted package database.
    available: Result<(), &'static str>,
    fields: Fields,
    free: u64,
    /// apt's output when it refuses to prepare or to install.
    unprepared: Option<&'static str>,
    uninstalled: Option<&'static str>,
    prepared: Cell<u32>,
    installs: Cell<u32>,
}

impl Dpkg {
    fn new() -> Self {
        Self {
            installed: RefCell::new(Some(complete(OLD))),
            available: Ok(()),
            fields: Fields {
                package: PACKAGE.into(),
                version: NEW.into(),
                architecture: "amd64".into(),
                installed_bytes: 100 << 20,
            },
            free: 1 << 30,
            unprepared: None,
            uninstalled: None,
            prepared: Cell::new(0),
            installs: Cell::new(0),
        }
    }
}

impl Packages for Dpkg {
    fn installed(&self) -> Result<Option<Installed>, String> {
        Ok(self.installed.borrow().clone())
    }

    fn check(&self) -> Result<(), String> {
        self.available.map_err(str::to_owned)
    }

    fn fields(&self, deb: &Path) -> Result<Fields, String> {
        assert_eq!(fs::read(deb).unwrap(), BYTES, "only verified bytes");
        Ok(self.fields.clone())
    }

    fn free_bytes(&self) -> Option<u64> {
        Some(self.free)
    }

    fn prepare(&self, deb: &Path) -> Result<(), String> {
        assert_eq!(fs::read(deb).unwrap(), BYTES);
        self.prepared.set(self.prepared.get() + 1);
        self.unprepared
            .map_or(Ok(()), |output| Err(output.to_owned()))
    }

    fn install(&self, deb: &Path) -> Result<(), String> {
        assert_eq!(fs::read(deb).unwrap(), BYTES);
        self.installs.set(self.installs.get() + 1);
        if let Some(output) = self.uninstalled {
            return Err(output.to_owned());
        }
        *self.installed.borrow_mut() = Some(complete(&self.fields.version));
        Ok(())
    }
}

fn request(tag: &str, size: usize) -> Vec<u8> {
    let mut line = serde_json::to_vec(&Request {
        schema: 1,
        tag: tag.into(),
        native_nightly: None,
        cohort: None,
        proxy: None,
        size: size as u64,
    })
    .unwrap();
    line.push(b'\n');
    line
}

fn sent(tag: &str, bytes: &[u8], end: &[u8]) -> Vec<u8> {
    [&request(tag, bytes.len()), bytes, end].concat()
}

/// Everything the helper answers to `input`.
fn serve_with(release: &Release, dpkg: &Dpkg, input: &[u8]) -> Vec<Reply> {
    let mut output = Vec::new();
    serve_into(release, dpkg, input, &mut output);
    output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

fn serve_into(release: &Release, dpkg: &Dpkg, input: &[u8], output: &mut dyn std::io::Write) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("private");
    fs::create_dir(&dir).unwrap();
    serve(
        &Site {
            package: if release.tag.starts_with("next-") {
                PACKAGE
            } else {
                "evb-viewer"
            },
            dir: &dir,
            packages: dpkg,
            updater: &|_| Ok(release.updater(LINUX, PublisherPolicy::LinuxPackage)),
        },
        &mut &*input,
        output,
    );
    let left: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".lock")
        .collect();
    assert_eq!(
        left,
        Vec::<std::ffi::OsString>::new(),
        "nothing stays behind"
    );
}

fn refusal(replies: &[Reply]) -> (Problem, &str) {
    match replies {
        [Reply::Refused { problem, detail }] => (*problem, detail),
        replies => panic!("expected one refusal, got {replies:?}"),
    }
}

#[test]
fn a_committed_package_is_installed_once() {
    let release = Release::new(LINUX, TAG);
    let dpkg = Dpkg::new();
    assert_eq!(
        serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT)),
        [Reply::Ready, Reply::Committed, Reply::Installed]
    );
    assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (1, 1));
    // The helper took the bytes from the app and only their digest from GitHub.
    assert!(
        !release
            .server
            .requests()
            .iter()
            .any(|(path, _)| path.starts_with(DOWNLOAD))
    );
}

#[test]
fn an_app_that_goes_away_without_a_commit_changes_nothing() {
    let release = Release::new(LINUX, TAG);
    for (end, replies) in [
        (&b""[..], &[Reply::Ready][..]),
        (&b"commit"[..], &[Reply::Ready][..]),
        (&b"cancel\n"[..], &[Reply::Ready][..]),
        // Taken back, because nobody confirmed it to the app.
        (&b"commit\n\n"[..], &[Reply::Ready, Reply::Committed][..]),
    ] {
        let dpkg = Dpkg::new();
        assert_eq!(serve_with(&release, &dpkg, &sent(TAG, BYTES, end)), replies);
        assert_eq!(dpkg.installs.get(), 0);
    }
    let dpkg = Dpkg::new();
    let mut cut = request(TAG, BYTES.len());
    cut.extend_from_slice(&BYTES[..5]);
    refusal(&serve_with(&release, &dpkg, &cut));
    assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
}

/// The reader of the answers opens the app again. Without it nothing is installed.
#[test]
fn a_commit_that_nobody_waits_for_changes_nothing() {
    let release = Release::new(LINUX, TAG);
    let dpkg = Dpkg::new();
    let mut ready = serde_json::to_vec(&Reply::Ready).unwrap();
    ready.push(b'\n');
    // Room for the first answer only.
    let mut room = vec![0; ready.len()];
    serve_into(
        &release,
        &dpkg,
        &sent(TAG, BYTES, COMMIT),
        &mut room.as_mut_slice(),
    );
    assert_eq!(room, ready);
    assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (1, 0));
}

#[test]
fn bytes_other_than_the_published_ones_never_reach_dpkg() {
    let release = Release::new(LINUX, TAG);
    let mut changed = BYTES.to_vec();
    changed[0] ^= 1;
    let longer = [BYTES, b"!"].concat();
    for bytes in [&changed[..], &longer] {
        let dpkg = Dpkg::new();
        let replies = serve_with(&release, &dpkg, &sent(TAG, bytes, COMMIT));
        assert_eq!(refusal(&replies).0, Problem::Unverified);
        assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
    }
}

#[test]
fn a_native_nightly_updates_the_installed_viewer_package() {
    let release = Release::for_product(LINUX, "v0.2.1-nightly.20261226.10", true);
    let mut dpkg = Dpkg::new();
    dpkg.installed
        .replace(Some(complete("0.2.1~nightly.20261226.9")));
    dpkg.fields.package = "evb-viewer".into();
    dpkg.fields.version = "0.2.1~nightly.20261226.10".into();
    let input = sent("v0.2.1-nightly.20261226.10", BYTES, COMMIT);
    assert_eq!(
        serve_with(&release, &dpkg, &input),
        [Reply::Ready, Reply::Committed, Reply::Installed]
    );
    assert_eq!(dpkg.installs.get(), 1);
}

#[test]
fn only_the_selected_release_is_accepted() {
    let release = Release::new(LINUX, TAG);
    for (wanted, problem) in [
        ("v0.1.631-nightly.20261220.1", Problem::Changed),
        ("v0.1.631-nightly.20261221.1", Problem::Changed),
        ("v0.1.632", Problem::Other),
        ("../../etc/passwd", Problem::Other),
        ("next-v0.1.631-nightly.20261220.2", Problem::Other),
    ] {
        let dpkg = Dpkg::new();
        let replies = serve_with(&release, &dpkg, &sent(wanted, BYTES, COMMIT));
        assert_eq!(refusal(&replies).0, problem, "{wanted}");
        assert_eq!(dpkg.installs.get(), 0);
    }
    landing(&release.server, NEXT, "next-v0.1.631-nightly.20261219.1");
    let dpkg = Dpkg::new();
    let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
    assert!(refusal(&replies).1.contains("withdrawn"));
}

#[test]
fn a_package_of_another_kind_is_refused_even_with_the_right_digest() {
    let release = Release::new(LINUX, TAG);
    let change: [fn(&mut Fields); 3] = [
        |fields| fields.package = "evb-viewer".into(),
        |fields| fields.architecture = "arm64".into(),
        |fields| fields.version = "0.1.632".into(),
    ];
    for change in change {
        let mut dpkg = Dpkg::new();
        change(&mut dpkg.fields);
        let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
        assert!(refusal(&replies).1.contains("the deb holds"));
        assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
    }
}

#[test]
fn an_installed_release_is_never_replaced_by_the_same_or_an_older_one() {
    let release = Release::new(LINUX, TAG);
    for installed in [NEW, "0.1.631~nightly.20261221.1", "0.1.631"] {
        let dpkg = Dpkg::new();
        *dpkg.installed.borrow_mut() = Some(complete(installed));
        let short = [request(TAG, BYTES.len() + 1), BYTES.to_vec()].concat();
        let replies = serve_with(&release, &dpkg, &short);
        assert_eq!(refusal(&replies).0, Problem::Unverified);
        // Installed by hand while the app ran: a restart is all that is left.
        assert_eq!(
            serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT)),
            [Reply::Ready, Reply::Committed, Reply::Installed]
        );
        assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
    }
    for installed in [None, Some("1:0.1.630")] {
        let dpkg = Dpkg::new();
        *dpkg.installed.borrow_mut() = installed.map(complete);
        let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
        assert_eq!(refusal(&replies).0, Problem::Other);
    }
    assert!(release.server.requests().is_empty());
}

#[test]
fn what_stands_in_the_way_is_said_before_the_app_closes() {
    let release = Release::new(LINUX, TAG);
    let mut full = Dpkg::new();
    full.free = 50 << 20;
    let mut locked = Dpkg::new();
    locked.unprepared = Some("E: Could not get lock /var/lib/dpkg/lock-frontend.");
    let mut lacking = Dpkg::new();
    lacking.unprepared = Some("The following packages have unmet dependencies:");
    for (dpkg, problem) in [
        (full, Problem::NoSpace),
        (locked, Problem::Busy),
        (lacking, Problem::Dependencies),
    ] {
        let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
        assert_eq!(refusal(&replies).0, problem);
        assert_eq!(dpkg.installs.get(), 0);
    }
    release
        .server
        .set(&format!("{REST}/next-{TAG}"), Response::status(429));
    let replies = serve_with(&release, &Dpkg::new(), &sent(TAG, BYTES, COMMIT));
    assert_eq!(refusal(&replies).0, Problem::Network);
}

#[test]
fn a_failed_install_is_judged_by_what_dpkg_holds() {
    let release = Release::new(LINUX, TAG);
    let mut dpkg = Dpkg::new();
    dpkg.uninstalled = Some("dpkg: error: No space left on device");
    assert_eq!(
        serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT)),
        [
            Reply::Ready,
            Reply::Committed,
            Reply::Refused {
                problem: Problem::NoSpace,
                detail: "dpkg: error: No space left on device".into(),
            }
        ]
    );
    assert_eq!(*dpkg.installed.borrow(), Some(complete(OLD)));
}

#[test]
fn a_release_without_a_deb_offers_nothing() {
    let mut release = Release::new(LINUX, TAG);
    release.record["assets"] = json!([]);
    release.publish();
    let updater = release.updater(LINUX, PublisherPolicy::LinuxPackage);
    let running = tag(STABLE);
    assert!(matches!(
        updater.check(&check(&running)),
        Ok(Selection::NoFeed { .. })
    ));
}

/// EVB Viewer itself, with the version before `v0.1.638` installed.
fn stable() -> (Release, Dpkg) {
    let mut dpkg = Dpkg::new();
    dpkg.fields.package = "evb-viewer".into();
    dpkg.fields.version = "0.1.638".into();
    *dpkg.installed.borrow_mut() = Some(complete("0.1.637"));
    (Release::new(LINUX, "v0.1.638"), dpkg)
}

#[test]
fn stable_updates_itself_from_its_own_releases() {
    let (release, dpkg) = stable();
    assert_eq!(
        serve_with(&release, &dpkg, &sent("v0.1.638", BYTES, COMMIT)),
        [Reply::Ready, Reply::Committed, Reply::Installed]
    );
    assert_eq!(dpkg.installs.get(), 1);
}

/// The website relays GitHub's digests for the other systems. Here they would
/// let a bad website and one local program install any package as root.
#[test]
fn digests_relayed_by_the_website_never_install_anything() {
    let (release, dpkg) = stable();
    release.block_github(503);
    let running = tag("v0.1.637");
    let request = CheckRequest {
        channel: Channel::Stable,
        ..check(&running)
    };
    // The same answer is enough where a publisher signature or the user stands behind it.
    let windows = Release::new(WIN, "v0.1.638");
    windows.block_github(503);
    available(&windows.updater(WIN, UNSIGNED), &request);

    let updater = release.updater(LINUX, PublisherPolicy::LinuxPackage);
    assert!(matches!(
        updater.check(&request),
        Err(Refusal::RateLimited(_))
    ));
    let replies = serve_with(&release, &dpkg, &sent("v0.1.638", BYTES, COMMIT));
    assert_eq!(refusal(&replies).0, Problem::Network);
    assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
}

#[test]
fn an_interrupted_install_is_finished_by_the_next_one() {
    let release = Release::new(LINUX, TAG);
    let cut_off = |version: &str| {
        let dpkg = Dpkg::new();
        *dpkg.installed.borrow_mut() = Some(Installed {
            version: version.into(),
            complete: false,
        });
        dpkg
    };
    // Killed while unpacking: dpkg still names the old version.
    let dpkg = cut_off(OLD);
    assert_eq!(
        serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT)),
        [Reply::Ready, Reply::Committed, Reply::Installed]
    );
    assert_eq!(dpkg.installs.get(), 1);
    // A package that cannot be set up is never reported as installed.
    let dpkg = cut_off(NEW);
    let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
    assert_eq!(refusal(&replies).0, Problem::Dependencies);
    assert_eq!(dpkg.installs.get(), 0);
}

#[test]
fn an_interrupted_package_database_never_reaches_ready_or_install() {
    let release = Release::new(LINUX, TAG);
    let mut dpkg = Dpkg::new();
    dpkg.available = Err("dpkg was interrupted");
    for end in [b"".as_slice(), COMMIT] {
        let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, end));
        assert_eq!(refusal(&replies).0, Problem::Dependencies);
        assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
        assert_eq!(dpkg.installed(), Ok(Some(complete(OLD))));
    }
    assert!(release.server.requests().is_empty());
}

#[test]
fn an_install_that_still_runs_is_left_alone() {
    let release = Release::new(LINUX, TAG);
    for output in [
        "the last update is still being installed",
        "dpkg: error: dpkg frontend lock was locked by another process with pid 7",
    ] {
        let mut dpkg = Dpkg::new();
        dpkg.available = Err(output);
        let replies = serve_with(&release, &dpkg, &sent(TAG, BYTES, COMMIT));
        assert_eq!(refusal(&replies).0, Problem::Busy, "{output}");
        assert_eq!((dpkg.prepared.get(), dpkg.installs.get()), (0, 0));
    }
    assert!(release.server.requests().is_empty());
}

/// Without this answer the app would commit, close and never come back.
#[cfg(target_os = "linux")]
#[test]
fn the_waiter_says_so_when_it_cannot_write_to_the_cache() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};
    let root = tempfile::tempdir().unwrap();
    let staging = root.path().join("cache");
    fs::create_dir(&staging).unwrap();
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o555)).unwrap();
    for staging in [staging, root.path().join("missing")] {
        let output = Command::new(env!("CARGO_BIN_EXE_evb-update-helper"))
            .arg("--relaunch")
            .arg(&staging)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        let reply: Reply = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(refusal(&[reply]).0, Problem::Other);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_waiter_confirms_the_commit_and_keeps_only_a_committed_result() {
    use evb_updater::linux::{read_line, read_result};
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    // Away from the app that Cargo builds beside it, which it would open.
    let built = Path::new(env!("CARGO_BIN_EXE_evb-update-helper"));
    let alone = tempfile::tempdir_in(built.parent().unwrap()).unwrap();
    let helper = alone.path().join("evb-update-helper");
    fs::hard_link(built, &helper).unwrap();
    for (committed, tag) in [
        (true, None),
        (true, Some("v0.2.0")),
        (false, Some("v0.2.0")),
    ] {
        let staging = tempfile::tempdir().unwrap();
        let mut waiter = Command::new(&helper)
            .arg("--relaunch")
            .arg(staging.path())
            .args(tag)
            // There is no app to open, and nobody to tell.
            .env("PATH", alone.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = waiter.stdin.take().unwrap();
        let mut output = waiter.stdout.take().unwrap();
        let mut said =
            || -> Reply { serde_json::from_slice(&read_line(&mut output).unwrap()).unwrap() };
        assert_eq!(said(), Reply::Ready);
        if committed {
            input.write_all(b"{\"state\":\"committed\"}\n").unwrap();
            assert_eq!(said(), Reply::Committed);
        }
        input.write_all(b"{\"state\":\"installed\"}\n").unwrap();
        drop(input);
        waiter.wait().unwrap();
        assert_eq!(
            read_result(staging.path()).unwrap(),
            committed.then(|| (Reply::Installed, tag.and_then(ReleaseTag::parse_tag)))
        );
    }
}

/// A maintainer script can hang. The user then gets a message, and no app that
/// is still being replaced.
#[cfg(target_os = "linux")]
#[test]
fn the_waiter_gives_up_on_an_installation_that_does_not_end() {
    use evb_updater::linux::{read_line, read_result, traces};
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let built = Path::new(env!("CARGO_BIN_EXE_evb-update-helper"));
    let place = tempfile::tempdir_in(built.parent().unwrap()).unwrap();
    let helper = place.path().join("evb-update-helper");
    fs::hard_link(built, &helper).unwrap();
    let script = |name: &str, text: &str| {
        let path = place.path().join(name);
        // Written by a child process so concurrent forks cannot inherit a write fd (ETXTBSY).
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "rm -f -- \"$1\" && cat > \"$1\" && chmod 0755 -- \"$1\"",
                "sh",
            ])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("#!/bin/sh\n{text}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let (opened, told) = (place.path().join("opened"), place.path().join("told"));
    script(
        evb_updater::Identity::THIS_BUILD.package_name(),
        &format!(": > '{}'", opened.display()),
    );
    script(
        "notify-send",
        &format!("printf '%s\\n' \"$@\" > '{}'", told.display()),
    );
    let run = |patience: &str, ends: bool| {
        let staging = tempfile::tempdir().unwrap();
        let mut waiter = Command::new(&helper)
            .arg("--relaunch")
            .arg(staging.path())
            .args([
                "v0.2.0",
                "It is still being installed.",
                "It is incomplete.",
            ])
            .env("PATH", format!("{}:/usr/bin:/bin", place.path().display()))
            .env("EVB_UPDATE_HELPER_PATIENCE_MS", patience)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = waiter.stdin.take().unwrap();
        let mut output = waiter.stdout.take().unwrap();
        read_line(&mut output).unwrap();
        input.write_all(b"{\"state\":\"committed\"}\n").unwrap();
        read_line(&mut output).unwrap();
        let input = if ends {
            input.write_all(b"{\"state\":\"installed\"}\n").unwrap();
            drop(input);
            None
        } else {
            Some(input)
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while waiter.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                waiter.kill().unwrap();
                waiter.wait().unwrap();
                panic!("the waiter still waits");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(input);
        assert!(traces(staging.path()).is_some());
        read_result(staging.path()).unwrap().unwrap()
    };

    let (reply, tag) = run("300", false);
    assert_eq!(refusal(&[reply]).0, Problem::Other);
    assert_eq!(tag, ReleaseTag::parse_tag("v0.2.0"));
    assert!(!opened.exists());
    let said = fs::read_to_string(&told).unwrap();
    assert!(said.ends_with("\nIt is still being installed.\n"), "{said}");

    fs::remove_file(&told).unwrap();
    assert_eq!(run("15000", true).0, Reply::Installed);
    assert!(opened.exists());
    assert!(!told.exists());

    // An app that the package left broken, then none at all.
    let app = place
        .path()
        .join(evb_updater::Identity::THIS_BUILD.package_name());
    fs::write(&app, "").unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o644)).unwrap();
    for _ in 0..2 {
        assert_eq!(run("15000", true).0, Reply::Installed);
        let said = fs::read_to_string(&told).unwrap();
        assert!(said.ends_with("\nIt is incomplete.\n"), "{said}");
        fs::remove_file(&told).unwrap();
        let _ = fs::remove_file(&app);
    }
}
