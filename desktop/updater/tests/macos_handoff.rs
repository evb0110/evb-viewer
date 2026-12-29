//! Only the copied CLI helper runs. No GUI executable, LaunchServices, or signing identity.
#![cfg(all(target_os = "macos", feature = "fixture"))]

use evb_updater::macos::{
    HANDOFF_SCHEMA, HELPER_EXECUTABLE, HELPER_IDENTIFIER, HandoffChannel, HandoffManifest, Journal,
    MOVE_FLAG, MacVerifier, Outcome, Phase, Recovery, fixture, obstacle, place_copy,
    prepare_helper, recover, report_launch,
};
use evb_updater::{Problem, PublisherPolicy, PublisherVerifier, Refusal, Updater};
use fixture::acknowledge_launch;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const OLDER: &str = "0.1.0";
const OLD: &str = "0.1.1";
const NEW: &str = "0.1.2-nightly.20261219.1";
const HIGHER: &str = "0.1.2";
const FIXTURE: &str = "EVB_UPDATE_HELPER_FIXTURE";

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn sign(path: &Path, id: &str) {
    run(Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--options", "runtime", "-i", id])
        .arg(format!("-r=designated => identifier \"{id}\""))
        .arg(path));
}

/// What the bundle holds besides its main executable.
#[derive(Clone, Copy)]
enum Edition<'a> {
    Native { helper: &'a str },
    NativeWithoutHelper,
    Electron,
}

const NATIVE: Edition = Edition::Native {
    helper: "/usr/bin/true",
};

fn make_bundle(path: &Path, version: &str, edition: Edition) {
    make_app(path, version, edition, fixture::BUNDLE_ID);
}

/// A versioned framework like Electron's, with signed code of its own.
fn make_electron_parts(app: &Path) {
    use std::os::unix::fs::symlink;
    let framework = app.join("Contents/Frameworks/Electron Framework.framework");
    let version = framework.join("Versions/A");
    fs::create_dir_all(version.join("Resources")).unwrap();
    fs::copy("/usr/bin/true", version.join("Electron Framework")).unwrap();
    fs::write(
        version.join("Resources/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.evb.viewer.updater-fixture.framework</string>
<key>CFBundleExecutable</key><string>Electron Framework</string>
<key>CFBundlePackageType</key><string>FMWK</string>
</dict></plist>"#,
    )
    .unwrap();
    symlink("A", framework.join("Versions/Current")).unwrap();
    for name in ["Electron Framework", "Resources"] {
        symlink(
            Path::new("Versions/Current").join(name),
            framework.join(name),
        )
        .unwrap();
    }
    sign(&framework, "com.evb.viewer.updater-fixture.framework");
    fs::create_dir_all(app.join("Contents/Resources")).unwrap();
    fs::write(app.join("Contents/Resources/app.asar"), b"archive").unwrap();
}

fn make_app(path: &Path, version: &str, edition: Edition, id: &str) {
    let bin = path.join("Contents/MacOS");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        path.join("Contents/Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{}</string>
<key>CFBundleExecutable</key><string>fixture</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#,
            id
        ),
    )
    .unwrap();
    // The Electron edition has to run, so its executable is one built here.
    let main = match edition {
        Edition::Electron => env!("CARGO_BIN_EXE_evb-update-helper"),
        _ => "/usr/bin/true",
    };
    fs::copy(main, bin.join("fixture")).unwrap();
    match edition {
        Edition::Native { helper } => {
            fs::copy(helper, bin.join(HELPER_EXECUTABLE)).unwrap();
            sign(&bin.join(HELPER_EXECUTABLE), HELPER_IDENTIFIER);
        }
        Edition::NativeWithoutHelper => {}
        Edition::Electron => make_electron_parts(path),
    }
    sign(path, id);
}

fn zip_app(app: &Path, zip: &Path) {
    run(Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--keepParent"])
        .arg(app)
        .arg(zip));
}

/// The verifier alone, on a candidate of the app `policy` names.
fn verify_candidate(
    version: &str,
    edition: Edition,
    zip: &str,
    policy: &PublisherPolicy,
) -> Result<String, String> {
    let PublisherPolicy::MacDeveloperId { bundle_id, .. } = *policy else {
        unreachable!()
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    let (installed, candidate) = (path.join("Old.app"), path.join("New.app"));
    make_app(&installed, OLD, NATIVE, bundle_id);
    make_app(&candidate, version, edition, bundle_id);
    let zip = path.join(zip);
    zip_app(&candidate, &zip);
    let scratch = path.join("scratch");
    fs::create_dir(&scratch).unwrap();
    MacVerifier::fixture(installed).verify(&zip, &scratch, policy)
}

struct Case {
    _root: tempfile::TempDir,
    target: PathBuf,
    stage: PathBuf,
    zip: PathBuf,
    new: &'static str,
    /// How long the launched app runs; without it, it never starts.
    runs_ms: Option<&'static str>,
    /// How the helper is started.
    flag: &'static str,
}

impl Case {
    fn new() -> Self {
        Self::updating_to(NEW, NATIVE)
    }

    fn updating_to(new: &'static str, edition: Edition) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let target = path.join("Old install.app");
        make_bundle(
            &target,
            OLD,
            Edition::Native {
                helper: env!("CARGO_BIN_EXE_evb-update-helper"),
            },
        );
        Self::replacing(root, target, new, edition)
    }

    fn replacing(
        root: tempfile::TempDir,
        target: PathBuf,
        new: &'static str,
        edition: Edition,
    ) -> Self {
        let path = root.path().canonicalize().unwrap();
        let stage = path.join("stage");
        let candidate = path.join("New copy.app");
        fs::create_dir_all(&stage).unwrap();
        make_bundle(&candidate, new, edition);
        let zip = stage.join(format!("EVB-Viewer-{new}-arm64.zip"));
        zip_app(&candidate, &zip);
        let manifest = HandoffManifest {
            schema: HANDOFF_SCHEMA,
            target: target.clone(),
            version: new.to_owned(),
            channel: HandoffChannel::Stable,
            native_nightly: Some(true),
            cohort: None,
            app: None,
        };
        prepare_helper(
            &stage,
            &manifest,
            &MacVerifier::fixture(target.clone()),
            &fixture::POLICY,
        )
        .unwrap();
        assert_eq!(HandoffManifest::load(&stage).unwrap(), manifest);
        let mut legacy = manifest.clone();
        legacy.native_nightly = None;
        let json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("native_nightly").is_none());
        assert_eq!(
            serde_json::from_value::<HandoffManifest>(json).unwrap(),
            legacy
        );
        Self {
            _root: root,
            stage,
            target,
            zip,
            new,
            runs_ms: None,
            flag: "--handoff",
        }
    }

    /// EVB Viewer Next replaces an Electron EVB Viewer with the native one.
    fn moving() -> Self {
        let mut case = Self::updating_to(NEW, NATIVE);
        fs::remove_dir_all(&case.target).unwrap();
        make_bundle(&case.target, OLD, Edition::Electron);
        let next = case.target.with_file_name("Next.app");
        let helper = env!("CARGO_BIN_EXE_evb-update-helper");
        let edition = Edition::Native { helper };
        make_app(&next, "0.1.3", edition, fixture::NEXT_BUNDLE_ID);
        let manifest = HandoffManifest {
            schema: HANDOFF_SCHEMA,
            target: case.target.clone(),
            version: NEW.to_owned(),
            channel: HandoffChannel::Stable,
            native_nightly: Some(true),
            cohort: None,
            app: None,
        };
        fixture::prepare_move(&case.stage, &manifest, &next).unwrap();
        case.flag = MOVE_FLAG;
        case
    }

    /// An app for all users, and the older copy of this user that takes the
    /// update instead. The helper of that copy is one that does nothing.
    fn older_copy() -> (Self, PathBuf, Running) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let shared = path.join("Shared/Old install.app");
        let helper = env!("CARGO_BIN_EXE_evb-update-helper");
        make_bundle(&shared, OLD, Edition::Native { helper });
        fs::copy(helper, shared.join("Contents/MacOS/fixture")).unwrap();
        sign(&shared, fixture::BUNDLE_ID);
        let target = path.join("home/Applications/Old install.app");
        make_bundle(&target, OLDER, NATIVE);
        let case = Self::replacing(root, target, NEW, NATIVE);
        let asking = Running::from(&shared);
        case.asked_by(&shared, asking.0.id());
        (case, shared, asking)
    }

    /// The app `shared`, running as `pid`, asks for the update of the target.
    fn asked_by(&self, shared: &Path, pid: u32) {
        let mut manifest = HandoffManifest::load(&self.stage).unwrap();
        manifest.app = Some(pid);
        let verifier = MacVerifier::fixture(shared.to_owned());
        prepare_helper(&self.stage, &manifest, &verifier, &fixture::POLICY).unwrap();
    }

    fn helper(&self) -> Command {
        let mut command = Command::new(self.stage.join(HELPER_EXECUTABLE));
        command.env(FIXTURE, "1");
        command.env(fixture::LAUNCHES_ENV, self.stage.join("launches"));
        if let Some(time) = self.runs_ms {
            command.env(fixture::RUN_ENV, time);
        }
        command
    }

    fn start(&self, stop: &str) -> Child {
        let mut child = self
            .helper()
            .arg(self.flag)
            .env(fixture::STOP_ENV, stop)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert!(
            ready.contains("\"event\":\"ready\"") && ready.contains(self.new),
            "{ready}"
        );
        assert_eq!(recover(&self.stage).unwrap(), Recovery::HelperRunning);
        assert_eq!(Updater::discard(&self.stage), Err(Refusal::Busy));
        child
    }

    fn version(&self, path: &Path, expected: &str) {
        let plist = fs::read_to_string(path.join("Contents/Info.plist")).unwrap();
        assert!(
            plist.contains(&format!("<string>{expected}</string>")),
            "{plist}"
        );
        run(Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(path));
    }

    fn phase(&self) -> Phase {
        Journal::load(&self.stage).unwrap().unwrap().phase
    }

    fn wait_phase(&self, phase: Phase) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.phase() != phase {
            assert!(
                Instant::now() < deadline,
                "expected {phase:?}, found {:?}",
                self.phase()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The installed version runs, as far as the helper can tell.
struct Running(Child);

impl Running {
    fn from(target: &Path) -> Self {
        let child = Command::new(target.join("Contents/MacOS").join(HELPER_EXECUTABLE))
            .args([fixture::RUN_FLAG, "60000"])
            .spawn()
            .unwrap();
        Self(child)
    }
}

/// A client holds a proxy of the installed app open.
fn proxy(target: &Path, argument: &str) -> Running {
    let image = target.join("Contents/MacOS").join(HELPER_EXECUTABLE);
    let image = if image.exists() {
        image
    } else {
        target.join("Contents/MacOS/fixture")
    };
    let mut command = Command::new(image);
    command.arg(argument).stdin(Stdio::piped());
    Running(command.spawn().unwrap())
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A native version whose helper can keep running.
fn runnable() -> Case {
    Case::updating_to(
        NEW,
        Edition::Native {
            helper: env!("CARGO_BIN_EXE_evb-update-helper"),
        },
    )
}

/// `app` was started and still runs.
fn runs(app: &Path) -> bool {
    let main = app.join("Contents/MacOS/fixture");
    let found = Command::new("/usr/bin/pgrep")
        .args(["-f", main.to_str().unwrap()])
        .output()
        .unwrap();
    found.status.success()
}

fn decide(child: &mut Child, decision: &str) {
    writeln!(child.stdin.take().unwrap(), "{decision}").unwrap();
}

#[test]
fn cancelled_or_lost_parent_leaves_the_original_and_allows_retry() {
    let case = Case::new();
    for decision in ["cancel", ""] {
        let mut child = case.start("");
        if decision.is_empty() {
            drop(child.stdin.take());
        } else {
            decide(&mut child, decision);
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(10));
        assert!(String::from_utf8_lossy(&output.stdout).contains("cancelled"));
        case.version(&case.target, OLD);
        assert!(case.zip.exists());
        assert_eq!(case.phase(), Phase::NotApplied);
    }
}

/// The app for all users stays as it is, whatever becomes of the update.
#[test]
fn a_user_without_the_rights_updates_a_copy_of_their_own() {
    for stop in ["", "swapped"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let shared = path.join("Shared/Old install.app");
        fs::create_dir(path.join("Shared")).unwrap();
        make_bundle(
            &shared,
            OLD,
            Edition::Native {
                helper: env!("CARGO_BIN_EXE_evb-update-helper"),
            },
        );
        let target = path.join("home/Applications/Old install.app");
        let placed = place_copy(&shared, &target, &path.join("stage")).unwrap();
        let placed = placed.expect("there was no copy yet");
        let case = Case::replacing(root, target.clone(), NEW, NATIVE);
        let mut child = case.start(stop);
        decide(&mut child, "commit");
        placed.keep();
        if stop.is_empty() {
            case.wait_phase(Phase::Launched);
            acknowledge_launch(&case.stage, &case.target, NEW).unwrap();
            assert!(child.wait().unwrap().success());
            case.version(&target, NEW);
        } else {
            assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
            fixture::recover(&case.stage).unwrap();
            case.version(&target, OLD);
        }
        case.version(&shared, OLD);
    }
}

/// Until the new version has shown a page, the older copy can come back.
#[test]
fn an_older_copy_of_the_user_stays_until_the_new_version_has_a_page() {
    for stop in ["", "swapped"] {
        let (case, shared, asking) = Case::older_copy();
        let swap = case.stage.join("swap.app");

        let mut child = case.start("");
        decide(&mut child, "cancel");
        assert_eq!(child.wait().unwrap().code(), Some(10));
        case.version(&case.target, OLDER);
        assert!(!swap.exists());

        let mut child = case.start(stop);
        decide(&mut child, "commit");
        drop(asking);
        if stop.is_empty() {
            case.wait_phase(Phase::Launched);
            case.version(&swap, OLDER);
            acknowledge_launch(&case.stage, &case.target, NEW).unwrap();
            assert!(child.wait().unwrap().success());
            case.version(&case.target, NEW);
        } else {
            assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
            case.version(&swap, OLDER);
            fixture::recover(&case.stage).unwrap();
            case.version(&case.target, OLDER);
        }
        assert!(!swap.exists());
        case.version(&shared, OLD);
    }
}

/// The reader quits the new version of their own copy before it has shown a page. An
/// MCP proxy of the app for all users, which asked for the update, holds up nothing.
#[test]
fn an_own_copy_that_reports_its_start_right_before_it_ends_stays() {
    let (case, shared, asking) = Case::older_copy();
    let mut held = proxy(&shared, "--mcp-proxy");
    let mut child = case.start("");
    decide(&mut child, "commit");
    drop(asking);
    case.wait_phase(Phase::Launched);
    assert!(report_launch(&case.stage, &case.target, NEW).unwrap());
    assert!(child.wait().unwrap().success());
    assert_eq!(case.phase(), Phase::Installed);
    case.version(&case.target, NEW);
    case.version(&shared, OLD);
    assert!(!case.stage.join("swap.app").exists());
    assert!(held.0.try_wait().unwrap().is_none());
}

/// Nothing is exchanged while the app that asked runs, and that one opens again.
#[test]
fn an_app_that_asked_and_never_ends_opens_again_and_the_older_copy_stays() {
    let (case, shared, _asking) = Case::older_copy();
    let mut child = case.start("");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(10));
    let journal = Journal::load(&case.stage).unwrap().unwrap();
    assert_eq!(journal.phase, Phase::NotApplied);
    let launches = fs::read_to_string(case.stage.join("launches")).unwrap();
    assert_eq!(launches, "free\n");
    case.version(&case.target, OLDER);
    case.version(&shared, OLD);
    assert!(!case.stage.join("swap.app").exists());
    let Recovery::Resolved(outcome) = fixture::recover(&case.stage).unwrap() else {
        panic!("not settled")
    };
    assert_eq!(outcome.problem(), Some(Problem::StillRunning));
}

/// The older copy could not read the files of the app that asked.
#[test]
fn after_a_failed_update_of_an_older_copy_the_app_that_asked_opens() {
    let (mut case, shared, asking) = Case::older_copy();
    case.runs_ms = Some("8000");
    let mut child = case.start("");
    decide(&mut child, "commit");
    drop(asking);
    assert_eq!(child.wait().unwrap().code(), Some(11));
    assert!(runs(&shared));
    case.version(&case.target, OLDER);
    case.version(&shared, OLD);
}

/// The files of the older copy change while the update waits, so it is neither
/// replaced nor opened. The app that asked opens again if it is still intact.
#[test]
fn when_an_older_copy_has_changed_only_an_intact_app_that_asked_opens() {
    for intact in [true, false] {
        let (mut case, shared, asking) = Case::older_copy();
        case.runs_ms = Some("8000");
        let mut child = case.start("");
        let changed = case.target.join("Contents/changed");
        fs::write(&changed, "by the user").unwrap();
        if !intact {
            fs::write(shared.join("Contents/changed"), "by someone").unwrap();
        }
        decide(&mut child, "commit");
        drop(asking);
        assert_eq!(child.wait().unwrap().code(), Some(10));
        assert_eq!(case.phase(), Phase::NotApplied);
        assert!(changed.exists());
        assert_eq!(runs(&shared), intact);
        let launches = fs::read_to_string(case.stage.join("launches")).unwrap_or_default();
        assert_eq!(launches, if intact { "free\n" } else { "" });
    }
}

/// The disk is full right after the app that asked has agreed to quit.
#[test]
fn an_update_that_cannot_be_written_down_opens_the_app_that_asked() {
    use std::os::unix::fs::PermissionsExt;
    let (mut case, shared, asking) = Case::older_copy();
    case.runs_ms = Some("8000");
    let launches = case.stage.join("launches");
    fs::write(&launches, "").unwrap();
    let mut child = case.start("");
    let writable = |mode| fs::set_permissions(&case.stage, fs::Permissions::from_mode(mode));
    writable(0o500).unwrap();
    decide(&mut child, "commit");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(fs::read_to_string(&launches).unwrap(), "");
    drop(asking);
    let status = child.wait().unwrap();
    writable(0o700).unwrap();
    assert_eq!(status.code(), Some(12));
    assert_eq!(fs::read_to_string(&launches).unwrap(), "free\n");
    assert!(runs(&shared));
    case.version(&case.target, OLDER);
}

/// The update of the user's own copy is asked for by the app for all users,
/// which has to end before the new version may start.
#[test]
fn the_swap_waits_for_the_app_that_asked_for_it() {
    let case = Case::new();
    let mut asking = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    case.asked_by(&case.target, asking.id());
    let mut child = case.start("");
    decide(&mut child, "commit");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(case.phase(), Phase::Committed);
    case.version(&case.target, OLD);
    asking.kill().unwrap();
    asking.wait().unwrap();
    case.wait_phase(Phase::Launched);
    case.version(&case.target, NEW);
    acknowledge_launch(&case.stage, &case.target, NEW).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn launch_ack_keeps_the_new_bundle() {
    let case = Case::new();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(_)
    ));
    assert!(child.wait().unwrap().success());
    assert_eq!(case.phase(), Phase::Installed);
    case.version(&case.target, NEW);
    assert!(!case.stage.join("swap.app").exists());
}

/// The user can close the app before its first page. Then nothing is confirmed,
/// and any later start that gets that far finishes the update.
#[test]
fn starts_without_a_page_keep_the_previous_bundle_until_one_has_a_page() {
    let case = runnable();
    let mut child = case.start("launched");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    for _ in 0..2 {
        let _app = Running::from(&case.target);
        assert_eq!(
            fixture::recover(&case.stage).unwrap(),
            Recovery::Pending {
                phase: Phase::Launched
            }
        );
        case.version(&case.target, NEW);
        case.version(&case.stage.join("swap.app"), OLD);
        assert!(!case.stage.join("launch-ack.json").exists());
    }
    let _app = Running::from(&case.target);
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(Outcome::Installed { .. })
    ));
    assert_eq!(case.phase(), Phase::Installed);
    assert!(!case.stage.join("swap.app").exists());
}

/// A new version can hang without a page. It is never ended, but once the user
/// ends it, however late, the previous one is back.
#[test]
fn a_version_that_ends_without_a_page_after_the_grace_period_is_replaced() {
    let case = runnable();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    let app = Running::from(&case.target);
    std::thread::sleep(fixture::timeouts().launch_grace * 2);
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(case.phase(), Phase::Launched);
    drop(app);
    assert_eq!(child.wait().unwrap().code(), Some(11));
    assert_eq!(case.phase(), Phase::RolledBack);
    case.version(&case.target, OLD);
    // The previous version ends itself if it finds the lock held.
    let launches = fs::read_to_string(case.stage.join("launches")).unwrap();
    assert_eq!(launches, "held\nfree\n");
}

const ELECTRON_PROXY: &str =
    "/Applications/EVB Viewer.app/Contents/Resources/app.asar/scripts/evb-mcp-proxy.mjs";

/// Both kinds of proxy are held open by another program before, during and after
/// the update. A new one from the new version keeps nothing busy either.
#[test]
fn an_update_goes_on_beside_mcp_proxies_and_does_not_end_them() {
    let case = runnable();
    let mut before = [
        proxy(&case.target, "--mcp-proxy"),
        proxy(&case.target, ELECTRON_PROXY),
    ];
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    let _after = proxy(&case.target, "--mcp-proxy");
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(_)
    ));
    assert!(child.wait().unwrap().success());
    assert_eq!(case.phase(), Phase::Installed);
    case.version(&case.target, NEW);
    for proxy in &mut before {
        assert!(proxy.0.try_wait().unwrap().is_none());
        // It still works, although its bundle is gone: it ends with its input.
        drop(proxy.0.stdin.take());
        assert!(proxy.0.wait().unwrap().success());
    }
}

/// A proxy of the new version shows nothing about the app.
#[test]
fn a_proxy_of_a_version_that_ended_does_not_keep_it() {
    let case = runnable();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    let _proxy = proxy(&case.target, "--mcp-proxy");
    assert_eq!(child.wait().unwrap().code(), Some(11));
    assert_eq!(case.phase(), Phase::RolledBack);
    case.version(&case.target, OLD);
}

/// The proxy of the Electron edition that Next replaces.
#[test]
fn a_move_goes_on_beside_a_proxy_of_the_electron_app() {
    let case = Case::moving();
    let mut held = proxy(&case.target, ELECTRON_PROXY);
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(_)
    ));
    assert!(child.wait().unwrap().success());
    case.version(&case.target, NEW);
    assert!(held.0.try_wait().unwrap().is_none());
}

#[test]
fn an_app_with_a_worker_that_never_ends_opens_again_and_says_why() {
    let case = runnable();
    let _worker = Running::from(&case.target);
    let mut child = case.start("");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(10));
    let journal = Journal::load(&case.stage).unwrap().unwrap();
    assert_eq!(journal.phase, Phase::NotApplied);
    case.version(&case.target, OLD);
    let launches = fs::read_to_string(case.stage.join("launches")).unwrap();
    assert_eq!(launches, "free\n");
    let Recovery::Resolved(outcome) = fixture::recover(&case.stage).unwrap() else {
        panic!("not settled")
    };
    assert_eq!(outcome.problem(), Some(Problem::StillRunning));
}

/// It has no page yet, or none to show, and the user quits it normally.
#[test]
fn a_version_that_reports_its_start_right_before_it_ends_stays() {
    let case = runnable();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    let app = Running::from(&case.target);
    assert!(report_launch(&case.stage, &case.target, NEW).unwrap());
    drop(app);
    assert!(child.wait().unwrap().success());
    assert_eq!(case.phase(), Phase::Installed);
    case.version(&case.target, NEW);
    assert!(!case.stage.join("swap.app").exists());
    // Nobody waits for it any more.
    assert!(!report_launch(&case.stage, &case.target, NEW).unwrap());
}

/// The helper can be stopped between its last journal entry and the removal of
/// the other copy, and the installed app can change before the next start.
#[test]
fn a_finished_transaction_checks_the_installed_bundle_before_it_drops_the_copy() {
    let mut installed = Case::updating_to(HIGHER, Edition::Electron);
    installed.runs_ms = Some("3000");
    let later = "0.1.3";
    for (case, phase, there, kept) in [
        (installed, Phase::Installed, HIGHER, OLD),
        (Case::new(), Phase::RolledBack, OLD, NEW),
    ] {
        let mut child = case.start("settled");
        decide(&mut child, "commit");
        assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
        assert_eq!(case.phase(), phase);
        let copy = case.stage.join("swap.app");
        case.version(&case.target, there);
        case.version(&copy, kept);

        // Its property list still reads well.
        let added = case.target.join("Contents/MacOS/added");
        fs::write(&added, b"not sealed").unwrap();
        for _ in 0..2 {
            let error = fixture::recover(&case.stage).unwrap_err().to_string();
            assert!(error.contains(copy.to_str().unwrap()), "{error}");
            assert!(error.contains(kept), "{error}");
            case.version(&copy, kept);
        }

        // Another version is intact, but nothing says yet that it runs.
        fs::remove_dir_all(&case.target).unwrap();
        make_bundle(&case.target, later, NATIVE);
        assert_eq!(
            fixture::recover(&case.stage).unwrap(),
            Recovery::Pending { phase }
        );
        case.version(&copy, kept);
        assert!(matches!(
            acknowledge_launch(&case.stage, &case.target, later).unwrap(),
            Recovery::Resolved(_)
        ));
        assert!(!copy.exists());
        case.version(&case.target, later);
    }

    let case = Case::new();
    let mut child = case.start("settled");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Resolved(Outcome::RolledBack { .. })
    ));
    assert!(!case.stage.join("swap.app").exists());
    case.version(&case.target, OLD);
}

/// The next update does not start while the other copy is still there.
#[test]
fn a_finished_transaction_stays_open_until_the_other_copy_is_removed() {
    let case = Case::new();
    let mut child = case.start("settled");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    let copy = case.stage.join("swap.app");
    let contents = copy.join("Contents");
    let allow = |mode| fs::set_permissions(&contents, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    let failed = [(); 2].map(|()| fixture::recover(&case.stage));
    let left = contents.exists();
    // Also lets the temporary directory go if this test fails.
    allow(0o755);
    assert!(left);
    for result in failed {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(copy.to_str().unwrap()), "{error}");
        assert!(!error.contains("damaged"), "{error}");
    }

    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Resolved(Outcome::RolledBack { .. })
    ));
    assert!(!copy.exists());
    case.version(&case.target, OLD);
}

/// The receipt names the code directory, which an added file does not change.
#[test]
fn a_receipt_releases_the_previous_bundle_only_if_the_installed_one_is_intact() {
    let case = runnable();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    let app = Running::from(&case.target);
    let added = case.target.join("Contents/MacOS/added");
    fs::write(&added, b"not sealed").unwrap();
    let pending = Recovery::Pending {
        phase: Phase::Launched,
    };
    assert_eq!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        pending
    );
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(12));
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("did not pass its check"), "{said}");
    assert_eq!(fixture::recover(&case.stage).unwrap(), pending);
    case.version(&case.stage.join("swap.app"), OLD);

    fs::remove_file(added).unwrap();
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Resolved(Outcome::Installed { .. })
    ));
    drop(app);
    case.version(&case.target, NEW);
    assert!(!case.stage.join("swap.app").exists());
}

#[test]
fn an_unreadable_new_version_gives_way_to_the_previous_one() {
    for stop in ["exchanged", "swapped", "launched"] {
        let case = Case::new();
        let mut child = case.start(stop);
        decide(&mut child, "commit");
        assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
        fs::write(case.target.join("Contents/Info.plist"), b"damaged").unwrap();
        assert!(matches!(
            fixture::recover(&case.stage).unwrap(),
            Recovery::Resolved(Outcome::RolledBack { .. })
        ));
        assert_eq!(case.phase(), Phase::RolledBack);
        case.version(&case.target, OLD);
        assert!(!case.stage.join("swap.app").exists());
    }
}

#[test]
fn an_unreadable_new_version_without_a_sound_previous_one_names_what_is_kept() {
    let case = Case::new();
    let mut child = case.start("swapped");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    let kept = case.stage.join("swap.app");
    let told = |case: &Case| {
        let error = fixture::recover(&case.stage).unwrap_err().to_string();
        for part in [&case.target, &kept] {
            assert!(error.contains(part.to_str().unwrap()), "{error}");
        }
        assert!(error.contains(OLD), "{error}");
        assert!(kept.is_dir());
    };
    let plist = case.target.join("Contents/Info.plist");
    fs::write(&plist, b"damaged").unwrap();
    fs::write(kept.join("Contents/MacOS/fixture"), b"damaged").unwrap();
    told(&case);
    assert_eq!(fs::read(&plist).unwrap(), b"damaged");
    fs::remove_dir_all(&case.target).unwrap();
    told(&case);
}

#[test]
fn absent_ack_restores_the_original() {
    let case = Case::new();
    let mut child = case.start("");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(11));
    assert_eq!(case.phase(), Phase::RolledBack);
    case.version(&case.target, OLD);
}

#[test]
fn interruptions_resolve_from_disk_even_if_the_selector_discards_scratch() {
    let case = Case::new();
    for (stop, swapped) in [
        ("verified", false),
        ("committed", false),
        ("swapping", false),
        ("exchanged", true),
        ("swapped", true),
        ("launched", true),
    ] {
        let mut child = case.start(stop);
        if stop == "verified" {
            child.kill().unwrap();
            child.wait().unwrap();
        } else {
            decide(&mut child, "commit");
            assert_eq!(
                child.wait().unwrap().code(),
                Some(fixture::STOP_EXIT_CODE),
                "{stop}"
            );
        }
        case.version(&case.target, if swapped { NEW } else { OLD });
        let zip = fs::read(&case.zip).unwrap();
        Updater::discard(&case.stage).unwrap();
        let result = case.helper().arg("--recover").output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(if swapped { 11 } else { 10 }),
            "{stop}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            case.phase(),
            if swapped {
                Phase::RolledBack
            } else {
                Phase::NotApplied
            }
        );
        case.version(&case.target, OLD);
        let first = recover(&case.stage).unwrap();
        assert_eq!(recover(&case.stage).unwrap(), first);
        fs::write(&case.zip, zip).unwrap();
    }
}

#[test]
fn rejected_identity_and_tampered_nested_helper_cannot_replace_the_live_copy() {
    let case = Case::new();
    let scratch = case.stage.join("scratch");
    fs::create_dir(&scratch).unwrap();
    let error = MacVerifier::new(case.target.clone())
        .verify(&case.zip, &scratch, &fixture::POLICY)
        .unwrap_err();
    assert!(error.contains("signature or identity refused"), "{error}");
    let mut child = case.start("");
    let nested = case
        .stage
        .join("swap.app/Contents/MacOS")
        .join(HELPER_EXECUTABLE);
    fs::write(nested, b"damaged").unwrap();
    decide(&mut child, "commit");
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(10));
    assert!(String::from_utf8_lossy(&result.stdout).contains("untrusted"));
    case.version(&case.target, OLD);
}

#[test]
fn interrupted_rollback_never_installs_an_untrusted_backup() {
    let case = Case::new();
    let mut child = case.start("exchanged");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    fs::write(
        case.stage.join("swap.app/Contents/MacOS/fixture"),
        b"damaged",
    )
    .unwrap();
    let result = case.helper().arg("--recover").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(case.stage.join("swap.app").is_dir());
    case.version(&case.target, NEW);
}

#[test]
fn stale_ack_and_a_journal_pointing_outside_staging_are_rejected() {
    let case = Case::new();
    let mut child = case.start("swapped");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    let journal_path = case.stage.join("journal.json");
    let bytes = fs::read(&journal_path).unwrap();
    let mut journal = Journal::load(&case.stage).unwrap().unwrap();
    journal.staged = case.target.clone();
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    assert!(fixture::recover(&case.stage).is_err());
    case.version(&case.target, NEW);
    fs::write(journal_path, bytes).unwrap();
    fs::write(
        case.stage.join("launch-ack.json"),
        br#"{"version":"0.1.1"}"#,
    )
    .unwrap();
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Resolved(_)
    ));
    case.version(&case.target, OLD);
}

/// The way back: Electron has no helper and never acknowledges its launch. A
/// main process that keeps running is the sign, and the old bundle waits for it.
#[test]
fn a_higher_electron_edition_is_installed_once_it_keeps_running() {
    let mut case = Case::updating_to(HIGHER, Edition::Electron);
    case.runs_ms = Some("8000");
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    case.version(&case.stage.join("swap.app"), OLD);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"outcome\":\"installed\""));
    assert_eq!(case.phase(), Phase::Installed);
    case.version(&case.target, HIGHER);
    assert!(!case.stage.join("swap.app").exists());
    // A native copy elsewhere shares the staging directory and must not undo it.
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, OLD).unwrap(),
        Recovery::Resolved(Outcome::Installed { .. })
    ));
    case.version(&case.target, HIGHER);
}

#[test]
fn an_electron_edition_that_does_not_keep_running_is_put_back_once() {
    for runs_ms in [None, Some("200")] {
        let mut case = Case::updating_to(HIGHER, Edition::Electron);
        case.runs_ms = runs_ms;
        let mut child = case.start("");
        decide(&mut child, "commit");
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(11), "{runs_ms:?}");
        assert_eq!(case.phase(), Phase::RolledBack);
        case.version(&case.target, OLD);
        assert!(matches!(
            fixture::recover(&case.stage).unwrap(),
            Recovery::Resolved(Outcome::RolledBack { .. })
        ));
        case.version(&case.target, OLD);
    }
}

#[test]
fn an_interrupted_way_back_keeps_both_bundles_only_while_electron_is_intact() {
    let framework = "Contents/Frameworks/Electron Framework.framework";
    for (stop, damaged) in [
        (
            "exchanged",
            format!("{framework}/Versions/A/Electron Framework"),
        ),
        ("swapped", "Contents/Resources/app.asar".to_owned()),
        ("launched", "Contents/Info.plist".to_owned()),
    ] {
        let case = Case::updating_to(HIGHER, Edition::Electron);
        let mut child = case.start(stop);
        decide(&mut child, "commit");
        assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
        let phase = case.phase();
        for _ in 0..2 {
            assert_eq!(
                fixture::recover(&case.stage).unwrap(),
                Recovery::Pending { phase },
                "{stop}"
            );
            case.version(&case.target, HIGHER);
            case.version(&case.stage.join("swap.app"), OLD);
        }

        let damaged = case.target.join(damaged);
        let mut bytes = fs::read(&damaged).unwrap();
        bytes.push(b'\n');
        fs::write(&damaged, bytes).unwrap();
        let result = case.helper().arg("--recover").output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(11),
            "{stop}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(case.phase(), Phase::RolledBack);
        case.version(&case.target, OLD);
    }
}

/// Forward again: Electron installs a later native version by its own means,
/// which finds whatever the first helper left behind.
#[test]
fn a_native_version_after_electron_starts_clean_and_can_update_again() {
    let later = "0.1.3";
    let case = Case::updating_to(HIGHER, Edition::Electron);
    let mut child = case.start("swapped");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    fs::remove_dir_all(&case.target).unwrap();
    make_bundle(
        &case.target,
        later,
        Edition::Native {
            helper: env!("CARGO_BIN_EXE_evb-update-helper"),
        },
    );
    // It is installed and intact, but only its own start releases the backup:
    // neither another copy nor another build of the same version counts.
    let phase = case.phase();
    let elsewhere = case.target.with_file_name("New copy.app");
    let ack = case.stage.join("launch-ack.json");
    for receipt in [
        None,
        Some(r#"{"version":"0.1.2","code_hash":"00"}"#),
        Some(r#"{"version":"0.1.3"}"#),
        Some(r#"{"version":"0.1.3","code_hash":"0000000000000000000000000000000000000000"}"#),
    ] {
        if let Some(receipt) = receipt {
            fs::write(&ack, receipt).unwrap();
        }
        for result in [
            fixture::recover(&case.stage),
            acknowledge_launch(&case.stage, &elsewhere, later),
        ] {
            if receipt == Some(r#"{"version":"0.1.3"}"#) {
                assert!(matches!(result.unwrap(), Recovery::Obstructed(_)));
            } else {
                assert_eq!(result.unwrap(), Recovery::Pending { phase }, "{receipt:?}");
            }
        }
        case.version(&case.target, later);
        case.version(&case.stage.join("swap.app"), OLD);
    }
    assert_eq!(
        acknowledge_launch(&case.stage, &case.target, later).unwrap(),
        Recovery::Resolved(Outcome::Installed {
            version: later.to_owned()
        })
    );
    case.version(&case.target, later);
    assert!(!case.stage.join("swap.app").exists());
    Updater::discard(&case.stage).unwrap();

    let next = case.target.with_file_name("Next copy.app");
    make_bundle(&next, "0.1.4", NATIVE);
    zip_app(&next, &case.stage.join(fixture::artifact_name("0.1.4")));
    let manifest = HandoffManifest {
        schema: HANDOFF_SCHEMA,
        target: case.target.clone(),
        version: "0.1.4".to_owned(),
        channel: HandoffChannel::Stable,
        native_nightly: Some(true),
        cohort: None,
        app: None,
    };
    prepare_helper(
        &case.stage,
        &manifest,
        &MacVerifier::fixture(case.target.clone()),
        &fixture::POLICY,
    )
    .unwrap();
    let mut child = case
        .helper()
        .arg("--handoff")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    decide(&mut child, "cancel");
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("\"event\":\"ready\""), "{said}");
}

#[test]
fn only_the_electron_edition_of_evb_viewer_may_lack_the_helper() {
    let own = "EVB-Viewer-0.1.2-arm64.zip";
    let check = |edition, policy| verify_candidate(HIGHER, edition, own, policy);
    check(Edition::Electron, &fixture::POLICY).unwrap();
    check(NATIVE, &fixture::POLICY).unwrap();
    for (edition, policy) in [
        (Edition::NativeWithoutHelper, &fixture::POLICY),
        (Edition::Electron, &fixture::NEXT_POLICY),
    ] {
        let error = check(edition, policy).unwrap_err();
        assert!(error.contains("missing update helper"), "{error}");
    }
    let error = verify_candidate(
        HIGHER,
        Edition::Electron,
        "EVB-Viewer-Next-0.1.2-arm64.zip",
        &fixture::POLICY,
    )
    .unwrap_err();
    assert!(error.contains("authenticated ZIP name"), "{error}");
}

#[test]
fn the_way_back_moves_forward_and_refuses_changed_code() {
    let case = Case::updating_to("0.1.0", Edition::Electron);
    let output = case.helper().arg("--handoff").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("does not move"), "{said}");
    case.version(&case.target, OLD);

    let case = Case::updating_to(HIGHER, Edition::Electron);
    let mut child = case.start("");
    fs::write(
        case.stage.join(
            "swap.app/Contents/Frameworks/Electron Framework.framework/Versions/A/Electron Framework",
        ),
        b"damaged",
    )
    .unwrap();
    decide(&mut child, "commit");
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(10));
    assert!(String::from_utf8_lossy(&result.stdout).contains("untrusted"));
    case.version(&case.target, OLD);
}

fn image_creation_busy(code: Option<i32>, stderr: &[u8]) -> bool {
    code == Some(16)
        || (code == Some(1) && stderr.trim_ascii() == b"hdiutil: create failed - Resource busy")
}

#[test]
fn hdiutil_can_report_a_busy_volume_with_a_generic_exit_code() {
    assert!(image_creation_busy(Some(16), b""));
    assert!(image_creation_busy(
        Some(1),
        b"hdiutil: create failed - Resource busy\n"
    ));
    assert!(!image_creation_busy(
        Some(1),
        b"hdiutil: create failed - Permission denied\n"
    ));
}

/// A disk image as the release builds it: the app, a link to Applications and
/// the window's picture.
fn make_image(dir: &Path, name: &str, version: &str, id: &str) -> PathBuf {
    let content = dir.join(format!("content of {name}"));
    fs::create_dir_all(content.join(".background")).unwrap();
    make_app(&content.join("EVB Viewer.app"), version, NATIVE, id);
    std::os::unix::fs::symlink("/Applications", content.join("Applications")).unwrap();
    let image = dir.join(name);
    // The system can briefly hold the volume it just built (EBUSY). Any other refusal fails here.
    for attempt in 1.. {
        let output = Command::new("/usr/bin/hdiutil")
            .args(["create", "-ov", "-format", "UDZO", "-volname", "Fixture"])
            .arg("-srcfolder")
            .arg(&content)
            .arg(&image)
            .output()
            .unwrap();
        if output.status.success() {
            break;
        }
        assert!(
            image_creation_busy(output.status.code(), &output.stderr) && attempt < 5,
            "hdiutil create, attempt {attempt}, {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        // chance-ok: DiskImages gives no event for the end of a transient EBUSY.
        std::thread::sleep(Duration::from_secs(attempt));
    }
    run(Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&image));
    image
}

fn open_images() -> String {
    let output = Command::new("/usr/bin/hdiutil").arg("info").output();
    String::from_utf8_lossy(&output.unwrap().stdout).into_owned()
}

#[test]
fn an_image_is_opened_for_an_administrator_only_with_the_right_app_in_it() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    let installed = path.join("Old.app");
    make_bundle(&installed, OLD, NATIVE);
    let good = fixture::artifact_name(HIGHER).replace(".zip", ".dmg");
    let image = make_image(&path, &good, HIGHER, fixture::BUNDLE_ID);
    fixture::verify_image(&image, &installed).unwrap();
    assert!(!open_images().contains(&good), "it stays open");

    // The mark of a download, and the image is still the same.
    fixture::quarantine(&image).unwrap();
    let mark = Command::new("/usr/bin/xattr")
        .args(["-p", "com.apple.quarantine"])
        .arg(&image)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&mark.stdout).contains("EVB Viewer"));
    fixture::verify_image(&image, &installed).unwrap();

    // Another version than its name says, another app, and changed bytes.
    let wrong = path.join("wrong");
    fs::create_dir(&wrong).unwrap();
    let image = make_image(&wrong, &good, NEW, fixture::BUNDLE_ID);
    let error = fixture::verify_image(&image, &installed).unwrap_err();
    assert!(error.to_string().contains("disk image name"), "{error}");
    let other = path.join("other");
    fs::create_dir(&other).unwrap();
    let image = make_image(&other, &good, HIGHER, "com.evb.viewer.another");
    fixture::verify_image(&image, &installed).unwrap_err();
    let mut bytes = fs::read(path.join(&good)).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    let changed = path.join("changed");
    fs::create_dir(&changed).unwrap();
    fs::write(changed.join(&good), bytes).unwrap();
    fixture::verify_image(&changed.join(&good), &installed).unwrap_err();
    assert!(!open_images().contains(&good), "it stays open");
}

/// Electron is only gone for good once the native EVB Viewer has shown a page.
#[test]
fn a_move_whose_new_app_dies_puts_electron_back_and_starts_it() {
    let mut case = Case::moving();
    case.runs_ms = Some("4000");
    let mut child = case.start("");
    case.version(&case.target, OLD);
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
    assert_eq!(child.wait().unwrap().code(), Some(11));
    assert_eq!(case.phase(), Phase::RolledBack);
    case.version(&case.target, OLD);
    assert!(runs(&case.target));
    assert!(!case.stage.join("swap.app").exists());
}

#[test]
fn a_move_is_finished_by_the_first_page_of_the_new_app() {
    let case = Case::moving();
    let mut child = case.start("");
    decide(&mut child, "commit");
    case.wait_phase(Phase::Launched);
    case.version(&case.stage.join("swap.app"), OLD);
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(_)
    ));
    assert!(child.wait().unwrap().success());
    case.version(&case.target, NEW);
    assert!(!case.stage.join("swap.app").exists());
}

#[test]
fn a_cancelled_move_leaves_electron_in_place() {
    let case = Case::moving();
    let mut child = case.start("");
    decide(&mut child, "cancel");
    assert_eq!(child.wait().unwrap().code(), Some(10));
    case.version(&case.target, OLD);
    assert!(!case.stage.join("swap.app").exists());
}

/// The power goes at each step, and Next is what the user starts afterwards.
#[test]
fn next_puts_electron_back_after_a_cut_move() {
    for (stop, swapped) in [
        ("committed", false),
        ("swapping", false),
        ("exchanged", true),
        ("swapped", true),
        ("launched", true),
    ] {
        let case = Case::moving();
        let mut child = case.start(stop);
        decide(&mut child, "commit");
        assert_eq!(
            child.wait().unwrap().code(),
            Some(fixture::STOP_EXIT_CODE),
            "{stop}"
        );
        case.version(&case.target, if swapped { NEW } else { OLD });
        let settled = fixture::recover_move(&case.stage).unwrap();
        assert!(
            matches!(settled, Recovery::Resolved(_)),
            "{stop}: {settled:?}"
        );
        case.version(&case.target, OLD);
        assert!(!case.stage.join("swap.app").exists(), "{stop}");
    }
}

#[test]
fn looking_for_an_obstacle_leaves_no_trace_and_sees_a_closed_staging_folder() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let app = root.join("EVB Viewer.app");
    make_bundle(&app, OLD, NATIVE);
    let caches = root.join("Caches");
    let staging = caches.join("viewer.update");
    let problem = || obstacle(&app, &staging).map(|blocked| blocked.problem);
    let close = |dir: &Path, mode| {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    };

    assert_eq!(problem(), None);
    assert!(!caches.exists());

    // The folder that would hold it is closed.
    fs::create_dir(&caches).unwrap();
    close(&caches, 0o500);
    assert_eq!(problem(), Some(Problem::UpdateFolder));
    close(&caches, 0o700);
    assert_eq!(problem(), None);
    assert!(!staging.exists());

    // The folder itself is closed, for writing or for everything.
    fs::create_dir(&staging).unwrap();
    for mode in [0o500, 0o000] {
        close(&staging, mode);
        assert_eq!(problem(), Some(Problem::UpdateFolder), "{mode:o}");
    }
    close(&staging, 0o700);
    assert_eq!(problem(), None);
    fs::remove_dir(&staging).unwrap();
    fs::write(&staging, "a file").unwrap();
    assert_eq!(problem(), Some(Problem::UpdateFolder));
}

/// The copy of one user goes into a folder that most users do not have yet.
#[test]
fn a_first_copy_needs_a_home_folder_that_can_take_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let home = root.join("home");
    let applications = home.join("Applications");
    let copy = applications.join("EVB Viewer.app");
    let staging = root.join("viewer.update");
    let problem = || obstacle(&copy, &staging).map(|blocked| blocked.problem);
    let close = |dir: &Path, mode| {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    };

    fs::create_dir(&home).unwrap();
    assert_eq!(problem(), None);
    assert!(!applications.exists());
    close(&home, 0o500);
    assert_eq!(problem(), Some(Problem::NeedsAdministrator));
    close(&home, 0o700);

    fs::create_dir(&applications).unwrap();
    assert_eq!(problem(), None);
    close(&applications, 0o500);
    assert_eq!(problem(), Some(Problem::NeedsAdministrator));
    close(&applications, 0o700);
}

#[test]
fn unreadable_ack_keeps_both_bundles_until_recovery_can_read_it() {
    let case = Case::new();
    let mut child = case.start("");
    let ack = case.stage.join(evb_updater::macos::ACK_FILE);
    fs::create_dir(&ack).unwrap();
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(12));
    assert_eq!(case.phase(), Phase::Launched);
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Obstructed(detail) if detail.contains(ack.to_str().unwrap()) && detail.contains("directory")
    ));
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
    fs::remove_dir(ack).unwrap();
    assert!(matches!(
        acknowledge_launch(&case.stage, &case.target, NEW).unwrap(),
        Recovery::Resolved(Outcome::Installed { .. })
    ));
}

#[test]
fn a_failed_commit_reopens_only_the_verified_original_after_unlocking() {
    for intact in [true, false] {
        let case = Case::new();
        let mut child = case.start("fail-committed");
        if !intact {
            fs::write(case.target.join("Contents/changed"), "changed").unwrap();
        }
        decide(&mut child, "commit");
        assert_eq!(child.wait().unwrap().code(), Some(10));
        assert_eq!(case.phase(), Phase::NotApplied);
        let launches = fs::read_to_string(case.stage.join("launches")).unwrap_or_default();
        assert_eq!(launches, if intact { "free\n" } else { "" });
        if intact {
            case.version(&case.target, OLD);
        }
    }
}

#[test]
fn a_persistent_journal_failure_does_not_reopen_the_target() {
    let case = Case::new();
    let mut child = case.start("");
    fs::create_dir(case.stage.join("journal.json.tmp")).unwrap();
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(12));
    assert_eq!(case.phase(), Phase::Verified);
    assert!(!case.stage.join("launches").exists());
    case.version(&case.target, OLD);
    case.version(&case.stage.join("swap.app"), NEW);
}

fn interrupted_launch() -> Case {
    let case = Case::new();
    let mut child = case.start("launched");
    decide(&mut child, "commit");
    assert_eq!(child.wait().unwrap().code(), Some(fixture::STOP_EXIT_CODE));
    case
}

#[test]
fn unreadable_receipt_allows_restoring_a_damaged_target() {
    for damage in ["Contents/Info.plist", "Contents/MacOS/added"] {
        let case = interrupted_launch();
        let ack = case.stage.join("launch-ack.json");
        fs::create_dir(&ack).unwrap();
        fs::write(case.target.join(damage), b"damaged").unwrap();
        // The obstruction also prevents final cleanup after the durable rollback.
        assert!(fixture::recover(&case.stage).is_err());
        assert_eq!(case.phase(), Phase::RolledBack);
        case.version(&case.target, OLD);
        fs::remove_dir(ack).unwrap();
        assert!(matches!(
            fixture::recover(&case.stage).unwrap(),
            Recovery::Resolved(Outcome::RolledBack { .. })
        ));
    }
}

#[test]
fn unreadable_receipt_and_codesign_timeout_keep_both_bundles() {
    let case = interrupted_launch();
    fs::create_dir(case.stage.join("launch-ack.json")).unwrap();
    let result = fixture::recover_with_codesign_timeout(&case.stage, "--verify");
    assert!(matches!(result, Recovery::Obstructed(detail) if detail.contains("launch-ack.json")));
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
}

#[test]
fn valid_receipt_and_code_hash_timeout_keep_the_good_update() {
    let case = interrupted_launch();
    assert!(report_launch(&case.stage, &case.target, NEW).unwrap());
    let result = fixture::recover_with_codesign_timeout(&case.stage, "-d");
    assert!(matches!(result, Recovery::Obstructed(detail) if detail.contains("hash")));
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Resolved(Outcome::Installed { .. })
    ));
}

#[test]
fn malformed_receipt_does_not_authorize_rollback() {
    let case = interrupted_launch();
    fs::write(case.stage.join("launch-ack.json"), b"{").unwrap();
    assert!(matches!(
        fixture::recover(&case.stage).unwrap(),
        Recovery::Obstructed(detail) if detail.contains("launch-ack.json")
    ));
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
}

#[test]
fn transient_plutil_read_failure_keeps_both_bundles() {
    let case = interrupted_launch();
    let plist = case.target.join("Contents/Info.plist");
    let bytes = fs::read(&plist).unwrap();
    assert!(report_launch(&case.stage, &case.target, NEW).unwrap());
    assert!(matches!(
        fixture::recover_with_unreadable_plist(&case.stage, &plist),
        Recovery::Obstructed(_)
    ));
    assert_eq!(fs::read(plist).unwrap(), bytes);
    case.version(&case.target, NEW);
    case.version(&case.stage.join("swap.app"), OLD);
}
