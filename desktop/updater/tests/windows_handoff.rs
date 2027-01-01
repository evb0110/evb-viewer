//! Portable tests for the Windows update launcher's handoff decisions.
//! The Win32 mechanisms and the selector's recheck are replaced by recording
//! fakes; the files, locks and result records are real.

use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use evb_updater::windows::{
    APP_EXECUTABLE, AppExit, AuthenticodeVerifier, HANDOFF_FILE, Handoff, HandoffChannel,
    InstallerExit, LAUNCHER_EXECUTABLE, LOCK_FILE, Outcome, Platform, RESULT_FILE, Recheck, Scope,
    StagedInstaller, Timeouts, installation_image, installed_scope, installer_directory,
    nsis_arguments, plain_form, plain_path, run_handoff,
};
use evb_updater::{Blocked, Problem, PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag};

const VERSION: &str = "0.1.700-nightly.20261220.1";
const PUBLISHER: &str = "Example Publisher";
const ENROLLED: PublisherPolicy = PublisherPolicy::WindowsAuthenticode {
    publisher: PUBLISHER,
};
const UNENROLLED: PublisherPolicy = PublisherPolicy::WindowsUnenrolled;

fn installer_name() -> String {
    format!("EVB-Viewer-Next-{VERSION}-x64-setup.exe")
}

struct Fixture {
    _root: tempfile::TempDir,
    staging: PathBuf,
    install: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("staging");
        // Spaces and Cyrillic, as in real per-user profile paths.
        let install = root
            .path()
            .join("Тест User")
            .join("Programs")
            .join("EVB Viewer");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&install).unwrap();
        for dir in [&install, &staging] {
            fs::write(dir.join(LAUNCHER_EXECUTABLE), b"this launcher").unwrap();
        }
        fs::write(install.join(APP_EXECUTABLE), b"old app").unwrap();
        fs::write(staging.join(installer_name()), b"MZ staged installer").unwrap();
        let fixture = Self {
            _root: root,
            staging,
            install,
        };
        fixture.write_handoff(serde_json::json!({}));
        fixture
    }

    /// Writes `handoff.json` with `overrides` merged over valid defaults.
    fn write_handoff(&self, overrides: serde_json::Value) {
        let mut handoff = serde_json::json!({
            "schema": 1,
            "app_pid": 4242,
            "install_dir": self.install,
            "version": VERSION,
            "channel": "nightly",
            "cohort": "07070707-0707-4707-8707-070707070707",
        });
        for (key, value) in overrides.as_object().unwrap() {
            handoff[key] = value.clone();
        }
        fs::write(
            self.staging.join(HANDOFF_FILE),
            serde_json::to_vec(&handoff).unwrap(),
        )
        .unwrap();
    }

    fn run(&self, platform: &FakePlatform, selector: &dyn Recheck) -> Outcome {
        platform.proxy_time.set(Duration::MAX);
        let timeouts = Timeouts {
            app_exit: Duration::from_secs(1),
            residual: Duration::from_millis(30),
            installer: Duration::from_secs(1),
            poll: Duration::from_millis(5),
        };
        run_handoff(&self.staging, platform, selector, timeouts)
    }

    fn result(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.staging.join(RESULT_FILE)).unwrap()).unwrap()
    }

    fn canonical_install(&self) -> PathBuf {
        fs::canonicalize(&self.install).unwrap()
    }
}

struct Attempt {
    exit: InstallerExit,
    app: Option<&'static [u8]>,
    tamper: bool,
    starts_app: bool,
}

impl Attempt {
    fn new(exit: InstallerExit, app: Option<&'static [u8]>) -> Self {
        Self {
            exit,
            app,
            tamper: false,
            starts_app: false,
        }
    }
}

struct FakePlatform {
    attempts: RefCell<Vec<Attempt>>,
    app: AppExit,
    /// Processes reported inside the installation, one list per poll.
    residual: RefCell<Vec<Vec<PathBuf>>>,
    /// MCP proxies of the app, and how many more a client starts after that.
    proxies: Cell<(usize, usize)>,
    /// Start the next proxy between `processes_inside` and `is_locked`.
    proxy_starts_before_lock: Cell<bool>,
    /// How long the launcher last gave them to end.
    proxy_time: Cell<Duration>,
    locked: Cell<Option<&'static str>>,
    scope: Result<Scope, Blocked>,
    installer_exit: InstallerExit,
    signer: &'static str,
    app_signer: &'static str,
    replace_app: Option<bool>,
    check_startup: Option<PathBuf>,
    fail_launch: bool,
    /// The new version has no update launcher, as in the Electron edition.
    drops_launcher: bool,
    events: RefCell<Vec<String>>,
    installer_args: RefCell<Vec<[String; 4]>>,
    installers: RefCell<Vec<PathBuf>>,
    launches: RefCell<Vec<PathBuf>>,
    notices: RefCell<Vec<String>>,
    /// A file that a failed setup takes away.
    loses: Option<&'static str>,
    verified: RefCell<Vec<PathBuf>>,
}

impl FakePlatform {
    fn new() -> Self {
        Self {
            attempts: RefCell::new(Vec::new()),
            app: AppExit::Exited,
            residual: RefCell::new(Vec::new()),
            proxies: Cell::new((0, 0)),
            proxy_starts_before_lock: Cell::new(false),
            proxy_time: Cell::new(Duration::MAX),
            locked: Cell::new(None),
            scope: Ok(Scope::ThisUser),
            installer_exit: InstallerExit::Code(0),
            signer: PUBLISHER,
            app_signer: PUBLISHER,
            replace_app: None,
            check_startup: None,
            fail_launch: false,
            drops_launcher: false,
            events: RefCell::new(Vec::new()),
            installer_args: RefCell::new(Vec::new()),
            installers: RefCell::new(Vec::new()),
            launches: RefCell::new(Vec::new()),
            notices: RefCell::new(Vec::new()),
            loses: None,
            verified: RefCell::new(Vec::new()),
        }
    }

    fn ran_installer(&self) -> bool {
        !self.installer_args.borrow().is_empty()
    }

    fn event(&self, event: &str) {
        self.events.borrow_mut().push(event.to_owned());
    }
}

impl Platform for FakePlatform {
    fn wait_for_app_exit(
        &self,
        pid: u32,
        app_exe: &Path,
        _timeout: Duration,
    ) -> io::Result<AppExit> {
        assert_eq!(pid, 4242);
        assert!(app_exe.ends_with(APP_EXECUTABLE));
        self.event("wait-app");
        Ok(self.app)
    }

    fn processes_inside(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        if self.proxies.get().0 > 0 {
            return Ok(vec![dir.join(APP_EXECUTABLE)]);
        }
        let mut residual = self.residual.borrow_mut();
        Ok(if residual.is_empty() {
            Vec::new()
        } else {
            residual.remove(0)
        })
    }

    fn app_runs(&self, app_exe: &Path) -> io::Result<bool> {
        if self.proxies.get().0 > 0 {
            return Ok(false);
        }
        let mut residual = self.residual.borrow_mut();
        Ok(!residual.is_empty()
            && residual
                .remove(0)
                .iter()
                .any(|image| image.file_name() == app_exe.file_name()))
    }

    fn end_proxies(&self, app_exe: &Path, timeout: Duration) {
        // What is left of the one wait, not a limit of its own.
        let last = self.proxy_time.replace(timeout);
        assert!(timeout < last, "{timeout:?} after {last:?}");
        assert!(app_exe.ends_with(APP_EXECUTABLE));
        let (_, more) = self.proxies.get();
        if self.proxy_starts_before_lock.get() {
            self.proxies.set((0, more));
        } else {
            self.proxies.set((more.min(1), more.saturating_sub(1)));
        }
    }

    fn is_locked(&self, path: &Path) -> io::Result<bool> {
        if self.proxy_starts_before_lock.get() && path.ends_with(APP_EXECUTABLE) {
            let (running, more) = self.proxies.get();
            if running == 0 && more > 0 {
                self.proxies.set((1, more - 1));
                return Ok(true);
            }
        }
        Ok(self.locked.get().is_some_and(|name| path.ends_with(name)))
    }

    fn verify_publisher(&self, path: &Path, publisher: &str) -> Result<(), String> {
        self.verified.borrow_mut().push(path.to_owned());
        let actual = if path.ends_with(APP_EXECUTABLE) {
            self.app_signer
        } else {
            self.signer
        };
        if actual == publisher {
            Ok(())
        } else {
            Err("signed by a different publisher".to_owned())
        }
    }

    fn scope(&self, _install_dir: &Path) -> Result<Scope, Blocked> {
        self.scope.clone()
    }

    fn run_installer(
        &self,
        installer: &Path,
        args: &[String; 4],
        _install_dir: &Path,
        _timeouts: Timeouts,
    ) -> io::Result<InstallerExit> {
        assert_eq!(fs::read(installer).unwrap(), b"MZ staged installer");
        let staging = installer.parent().unwrap();
        if staging.join("stage.json").exists() {
            assert_eq!(
                evb_updater::Updater::discard(staging),
                Err(Refusal::Busy),
                "real selector must still own the verified stage during execution"
            );
            #[cfg(windows)]
            assert!(fs::OpenOptions::new().write(true).open(installer).is_err());
        }
        self.event("run-installer");
        self.installer_args.borrow_mut().push(args.clone());
        self.installers.borrow_mut().push(installer.to_owned());
        if !self.attempts.borrow().is_empty() {
            let attempt = self.attempts.borrow_mut().remove(0);
            let dir = Path::new(args[3].strip_prefix("/D=").unwrap());
            let app = dir.join(APP_EXECUTABLE);
            if let Some(bytes) = attempt.app {
                fs::write(&app, bytes).unwrap();
            } else if app.exists() {
                fs::remove_file(&app).unwrap();
            }
            if attempt.tamper {
                fs::write(installer, b"different installer bytes").unwrap();
            }
            if attempt.starts_app {
                self.residual.borrow_mut().push(vec![app]);
            }
            return Ok(attempt.exit);
        }
        if self
            .replace_app
            .unwrap_or(self.installer_exit == InstallerExit::Code(0))
        {
            let dir = Path::new(args[3].strip_prefix("/D=").unwrap());
            fs::write(dir.join(APP_EXECUTABLE), b"new app").unwrap();
            if self.drops_launcher {
                fs::remove_file(dir.join(LAUNCHER_EXECUTABLE)).unwrap();
            }
        }
        if let Some(name) = self.loses {
            let dir = Path::new(args[3].strip_prefix("/D=").unwrap());
            fs::remove_file(dir.join(name)).unwrap();
        }
        Ok(self.installer_exit)
    }

    fn launch_app(&self, app_exe: &Path, _: bool) -> io::Result<()> {
        if let Some(dir) = &self.check_startup {
            let lock = File::open(dir.join(LOCK_FILE))?;
            assert!(
                lock.try_lock().is_ok(),
                "startup would see the launcher as still active"
            );
            assert!(
                dir.join(RESULT_FILE).is_file(),
                "startup must see the result"
            );
        }
        if self.fail_launch {
            return Err(io::Error::other("spawn failed"));
        }
        self.event("launch");
        self.launches.borrow_mut().push(app_exe.to_owned());
        Ok(())
    }

    fn notify(&self, text: &str) {
        self.notices.borrow_mut().push(text.to_owned());
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Stands in for `Updater::recheck`: calls the launcher's verifier the way
/// `seal` does for an enrolled policy and records what it was asked.
struct FakeSelector {
    refusal: Option<Refusal>,
    retry_refusal: Option<Refusal>,
    policy: PublisherPolicy,
    artifact: Option<PathBuf>,
    requests: RefCell<Vec<(PathBuf, HandoffChannel, Option<String>)>>,
    stage_alive: std::rc::Rc<Cell<bool>>,
}

impl FakeSelector {
    fn new(policy: PublisherPolicy) -> Self {
        Self {
            refusal: None,
            retry_refusal: None,
            policy,
            artifact: None,
            requests: RefCell::new(Vec::new()),
            stage_alive: std::rc::Rc::new(Cell::new(false)),
        }
    }

    fn refusing(refusal: Refusal) -> Self {
        Self {
            refusal: Some(refusal),
            ..Self::new(UNENROLLED)
        }
    }
}

struct FakeStage {
    digest: String,
    tag: ReleaseTag,
    path: PathBuf,
    alive: std::rc::Rc<Cell<bool>>,
}

impl StagedInstaller for FakeStage {
    fn version(&self) -> &str {
        self.tag.version()
    }

    fn installer(&self) -> &Path {
        assert!(self.alive.get());
        &self.path
    }

    fn sha256_hex(&self) -> String {
        self.digest.clone()
    }
}

impl Drop for FakeStage {
    fn drop(&mut self) {
        self.alive.set(false);
    }
}

impl Recheck for FakeSelector {
    fn policy(&self) -> PublisherPolicy {
        self.policy
    }

    fn recheck(
        &self,
        staging: &Path,
        handoff: &Handoff,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Box<dyn StagedInstaller>, Refusal> {
        self.requests.borrow_mut().push((
            staging.to_owned(),
            handoff.channel,
            handoff.cohort.clone(),
        ));
        if self.requests.borrow().len() == 2
            && let Some(refusal) = &self.retry_refusal
        {
            return Err(refusal.clone());
        }
        if let Some(refusal) = &self.refusal {
            return Err(refusal.clone());
        }
        let path = self
            .artifact
            .clone()
            .unwrap_or_else(|| staging.join(installer_name()));
        if self.policy != UNENROLLED {
            verifier
                .verify(&path, &staging.join("scratch"), &self.policy)
                .map_err(Refusal::Publisher)?;
        }
        self.stage_alive.set(true);
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(fs::read(&path).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Box::new(FakeStage {
            digest,
            tag: ReleaseTag::parse_version(VERSION).unwrap(),
            path,
            alive: self.stage_alive.clone(),
        }))
    }
}

#[test]
fn installs_silently_into_the_existing_directory_and_relaunches() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    let selector = FakeSelector::new(UNENROLLED);

    let outcome = fixture.run(&platform, &selector);

    assert_eq!(outcome, Outcome::Installed);
    let staging = fs::canonicalize(&fixture.staging).unwrap();
    assert_eq!(
        *selector.requests.borrow(),
        [(
            staging,
            HandoffChannel::Nightly,
            Some("07070707-0707-4707-8707-070707070707".to_owned())
        )]
    );
    let install = fixture.canonical_install();
    let expected = installer_directory(&install).unwrap();
    assert_eq!(
        *platform.installer_args.borrow(),
        [[
            "--updated".to_owned(),
            "/currentuser".to_owned(),
            "/S".to_owned(),
            format!("/D={expected}")
        ]]
    );
    assert_eq!(
        *platform.events.borrow(),
        ["wait-app", "run-installer", "launch"]
    );
    let app = plain_path(&install.join(APP_EXECUTABLE)).unwrap();
    assert_eq!(*platform.launches.borrow(), [app]);
    // Setup writes how it was started into RunOnce, and Windows never starts a
    // program from there whose path has this form.
    let command = platform.installers.borrow()[0].display().to_string()
        + &platform.installer_args.borrow()[0].join(" ");
    assert!(!command.contains(r"\\?\"), "{command}");
    assert!(
        !selector.stage_alive.get(),
        "the stage is released after the installer exits"
    );
    assert!(
        platform.verified.borrow().is_empty(),
        "unenrolled builds run no publisher check"
    );
    let result = fixture.result();
    assert_eq!(result["outcome"], "installed");
    assert_eq!(result["version"], VERSION);
}

#[test]
fn a_new_version_without_an_update_launcher_is_installed_and_started() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        drops_launcher: true,
        ..FakePlatform::new()
    };

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::Installed);
    assert!(!fixture.install.join(LAUNCHER_EXECUTABLE).exists());
    assert_eq!(
        *platform.events.borrow(),
        ["wait-app", "run-installer", "launch"]
    );
}

#[test]
fn enrolled_build_checks_the_pin_on_installer_and_installed_app() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::new(ENROLLED));

    assert_eq!(outcome, Outcome::Installed);
    let verified = platform.verified.borrow();
    assert_eq!(verified.len(), 2);
    assert!(verified[0].ends_with(installer_name()));
    assert_eq!(
        verified[1],
        fixture.canonical_install().join(APP_EXECUTABLE)
    );
}

#[test]
fn enrolled_build_rejects_another_signer_and_keeps_the_working_version() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        signer: "Someone Else",
        ..FakePlatform::new()
    };

    let outcome = fixture.run(&platform, &FakeSelector::new(ENROLLED));

    assert!(
        matches!(
            outcome,
            Outcome::Rejected {
                discarded: true,
                relaunched: true,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(!platform.ran_installer());
    assert_eq!(
        fs::read(fixture.install.join(APP_EXECUTABLE)).unwrap(),
        b"old app"
    );
    assert_eq!(*platform.events.borrow(), ["wait-app", "launch"]);
}

#[test]
fn installed_executable_from_another_signer_is_not_started() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        app_signer: "Someone Else",
        ..FakePlatform::new()
    };
    let outcome = fixture.run(&platform, &FakeSelector::new(ENROLLED));
    assert!(
        matches!(outcome, Outcome::InstalledUnverified { .. }),
        "{outcome:?}"
    );
    assert!(platform.launches.borrow().is_empty());
}

#[test]
fn relaunch_can_read_the_result_and_is_not_blocked_by_the_handoff_probe() {
    for exit in [0, 2] {
        let fixture = Fixture::new();
        let platform = FakePlatform {
            installer_exit: InstallerExit::Code(exit),
            check_startup: Some(fixture.staging.clone()),
            ..FakePlatform::new()
        };
        fixture.run(&platform, &FakeSelector::new(UNENROLLED));
        assert_eq!(platform.launches.borrow().len(), 1);
        assert!(
            !fixture.staging.join(HANDOFF_FILE).exists(),
            "the request cannot be replayed"
        );
    }
}

#[test]
fn failed_or_noop_install_never_starts_the_wrong_binary() {
    for code in [0, 2] {
        let fixture = Fixture::new();
        let platform = FakePlatform {
            installer_exit: InstallerExit::Code(code),
            replace_app: Some(code != 0),
            ..FakePlatform::new()
        };
        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));
        if code == 0 {
            assert!(
                matches!(outcome, Outcome::InstalledUnverified { .. }),
                "{outcome:?}"
            );
        } else {
            assert!(
                matches!(outcome, Outcome::RecoveryRequired { .. }),
                "{outcome:?}"
            );
        }
        assert!(platform.launches.borrow().is_empty());
        assert_eq!(platform.notices.borrow().len(), 1);
    }
}

#[test]
fn stale_launcher_cannot_update_or_restart_a_different_installation() {
    let fixture = Fixture::new();
    fs::write(
        fixture.install.join(LAUNCHER_EXECUTABLE),
        b"different version",
    )
    .unwrap();
    let platform = FakePlatform::new();
    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert!(
        matches!(
            outcome,
            Outcome::Rejected {
                relaunched: false,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(platform.events.borrow().is_empty());
}

#[test]
fn failed_spawn_corrects_the_result_on_disk() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        fail_launch: true,
        ..FakePlatform::new()
    };
    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert!(matches!(outcome, Outcome::InstalledUnverified { .. }));
    assert_eq!(fixture.result()["outcome"], "installed-unverified");
}

#[test]
fn malformed_or_missing_pins_fail_closed_in_the_verifier() {
    let platform = FakePlatform {
        signer: "CN=Example Publisher",
        ..FakePlatform::new()
    };
    let verifier = AuthenticodeVerifier {
        platform: &platform,
    };
    for pin in [
        "CN=Example Publisher",
        " Example Publisher",
        "Example\nPublisher",
        "",
    ] {
        let policy = PublisherPolicy::WindowsAuthenticode { publisher: pin };
        assert!(
            verifier
                .verify(Path::new("setup.exe"), Path::new("scratch"), &policy)
                .is_err(),
            "{pin:?}"
        );
    }
    assert!(
        verifier
            .verify(Path::new("setup.exe"), Path::new("scratch"), &UNENROLLED)
            .is_err()
    );
    let mac = PublisherPolicy::MacDeveloperId {
        team_id: "ABCDE12345",
        bundle_id: "com.evb.viewer",
    };
    assert!(
        verifier
            .verify(Path::new("setup.exe"), Path::new("scratch"), &mac)
            .is_err()
    );
    assert!(platform.verified.borrow().is_empty());
}

#[test]
fn handoff_cannot_carry_a_pin_digest_or_path_to_run() {
    for field in [
        "publisher",
        "publisherName",
        "sha256",
        "installer",
        "skip_verification",
    ] {
        let fixture = Fixture::new();
        fixture.write_handoff(serde_json::json!({ field: "Attacker" }));
        let platform = FakePlatform::new();
        let selector = FakeSelector::new(UNENROLLED);

        let outcome = fixture.run(&platform, &selector);

        assert!(
            matches!(outcome, Outcome::Rejected { .. }),
            "{field}: {outcome:?}"
        );
        assert!(selector.requests.borrow().is_empty());
        assert!(!platform.ran_installer());
    }
}

#[test]
fn malformed_handoff_is_rejected_before_anything_runs() {
    for overrides in [
        serde_json::json!({ "schema": 2 }),
        serde_json::json!({ "channel": "beta" }),
        serde_json::json!({ "install_dir": "relative\\EVB Viewer" }),
        serde_json::json!({ "app_pid": -1 }),
        serde_json::json!({ "app_pid": 0 }),
    ] {
        let fixture = Fixture::new();
        fixture.write_handoff(overrides.clone());
        let platform = FakePlatform::new();

        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        assert!(
            matches!(
                outcome,
                Outcome::Rejected {
                    relaunched: false,
                    ..
                }
            ),
            "{overrides}: {outcome:?}"
        );
        assert!(platform.events.borrow().is_empty());
    }
}

#[test]
fn refusals_map_to_retry_discard_or_unsupported() {
    let cases = [
        (
            Refusal::Unavailable("api.github.com rate limit".to_owned()),
            "deferred",
        ),
        (
            Refusal::Integrity("staged bytes no longer match".to_owned()),
            "rejected",
        ),
        (
            Refusal::Withdrawn {
                staged: ReleaseTag::parse_version(VERSION).unwrap(),
                now: None,
            },
            "replaced",
        ),
        (
            Refusal::UnsupportedTrustPath("no running version was compiled into the launcher"),
            "rejected",
        ),
    ];
    for (refusal, expected) in cases {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();

        let outcome = fixture.run(&platform, &FakeSelector::refusing(refusal.clone()));

        assert_eq!(fixture.result()["outcome"], expected, "{refusal:?}");
        assert_eq!(fixture.result()["relaunched"], true, "{refusal:?}");
        assert!(!platform.ran_installer(), "{outcome:?}");
        let discarded = matches!(
            outcome,
            Outcome::Rejected {
                discarded: true,
                ..
            }
        );
        assert_eq!(
            discarded,
            matches!(refusal, Refusal::Integrity(_)),
            "{refusal:?}"
        );
    }
}

#[test]
fn selector_busy_writes_no_result() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::refusing(Refusal::Busy));

    assert_eq!(outcome, Outcome::Busy);
    assert!(!fixture.staging.join(RESULT_FILE).exists());
}

#[test]
fn the_setup_is_told_which_installation_to_replace() {
    let fixture = Fixture::new();
    let mut platform = FakePlatform::new();
    platform.scope = Ok(Scope::AllUsers);
    fixture.write_handoff(serde_json::json!({"automatic": false}));
    fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert!(!platform.ran_installer());
    fixture.write_handoff(serde_json::json!({}));
    fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(platform.installer_args.borrow()[0][1], "/allusers");

    let fixture = Fixture::new();
    let mut platform = FakePlatform::new();
    platform.scope = Err(Blocked::new(Problem::ByHand, "not recorded"));
    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(
        outcome,
        Outcome::Deferred {
            reason: "not recorded".to_owned(),
            problem: Problem::ByHand,
            relaunched: true,
        }
    );
    assert!(!platform.ran_installer());
    assert_eq!(platform.launches.borrow().len(), 1);
}

#[test]
fn an_installation_is_only_known_by_one_record_of_its_own_folder() {
    let root = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.to_str().unwrap().to_owned()
    };
    let (own, shared) = (dir("own"), dir("shared"));
    let gone = root.path().join("gone").to_str().unwrap().to_owned();
    let some = |dir: &String| Ok(Some(dir.clone()));
    let scope = |ours: &str, this_user, all_users| {
        installed_scope(Path::new(ours), this_user, all_users).map_err(|blocked| blocked.problem)
    };
    // Both copies are installed: each is known as what it is.
    assert_eq!(scope(&own, some(&own), some(&shared)), Ok(Scope::ThisUser));
    assert_eq!(
        scope(&shared, some(&own), some(&shared)),
        Ok(Scope::AllUsers)
    );
    assert_eq!(scope(&own, some(&own), Ok(None)), Ok(Scope::ThisUser));
    assert_eq!(scope(&shared, Ok(None), some(&shared)), Ok(Scope::AllUsers));
    assert_eq!(scope(&own, some(&own), some(&gone)), Ok(Scope::ThisUser));
    // Anything else stops before the download.
    for (this_user, all_users) in [
        (Ok(None), Ok(None)),
        (Ok(None), some(&shared)),
        (some(&own), some(&own)),
        (some(&own), Err(io::ErrorKind::PermissionDenied.into())),
        (Err(io::ErrorKind::PermissionDenied.into()), some(&own)),
    ] {
        assert_eq!(scope(&own, this_user, all_users), Err(Problem::ByHand));
    }
}

/// The case that happens is a folder on a network drive, which no test computer
/// has. A name that ends with a dot is refused by the same check.
#[test]
fn a_folder_that_the_setup_cannot_take_is_known_before_the_app_closes() {
    let root = tempfile::tempdir().unwrap();
    let ours = fs::canonicalize(root.path()).unwrap().join("EVB Viewer.");
    fs::create_dir(&ours).unwrap();
    assert!(installer_directory(&ours).is_err());
    let recorded = ours.to_str().unwrap().to_owned();
    assert_eq!(
        installed_scope(&ours, Ok(Some(recorded)), Ok(None)).map_err(|blocked| blocked.problem),
        Err(Problem::ByHand)
    );
}

#[test]
fn installer_outside_the_staging_directory_is_not_run() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    let elsewhere = fixture.install.join("setup.exe");
    fs::write(&elsewhere, b"MZ staged installer").unwrap();
    let selector = FakeSelector {
        artifact: Some(elsewhere),
        ..FakeSelector::new(UNENROLLED)
    };

    let outcome = fixture.run(&platform, &selector);

    assert!(
        matches!(
            outcome,
            Outcome::Rejected {
                relaunched: true,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(!platform.ran_installer());
}

#[test]
fn staging_inside_the_installation_is_refused() {
    let fixture = Fixture::new();
    let nested = fixture.install.join("pending");
    fs::create_dir_all(&nested).unwrap();
    fs::copy(
        fixture.staging.join(HANDOFF_FILE),
        nested.join(HANDOFF_FILE),
    )
    .unwrap();
    fs::copy(
        fixture.staging.join(LAUNCHER_EXECUTABLE),
        nested.join(LAUNCHER_EXECUTABLE),
    )
    .unwrap();
    let platform = FakePlatform::new();
    let selector = FakeSelector::new(UNENROLLED);

    let outcome = run_handoff(&nested, &platform, &selector, Timeouts::default());

    assert!(
        matches!(
            outcome,
            Outcome::Rejected {
                relaunched: false,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(selector.requests.borrow().is_empty());
    assert!(!platform.ran_installer());
}

#[test]
fn installation_without_the_app_executable_is_refused() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.install.join(APP_EXECUTABLE)).unwrap();
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert!(
        matches!(
            outcome,
            Outcome::Rejected {
                relaunched: false,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(platform.events.borrow().is_empty());
}

#[test]
fn app_that_does_not_exit_defers_and_nothing_else_happens() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        app: AppExit::StillRunning,
        ..FakePlatform::new()
    };
    let selector = FakeSelector::new(UNENROLLED);

    let outcome = fixture.run(&platform, &selector);

    assert_eq!(
        outcome,
        Outcome::Deferred {
            reason: "the app did not exit".to_owned(),
            problem: Problem::StillRunning,
            relaunched: false
        }
    );
    assert_eq!(*platform.events.borrow(), ["wait-app"]);
    assert!(selector.requests.borrow().is_empty());
}

#[test]
fn reused_process_id_counts_as_exited() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        app: AppExit::NotRunning,
        ..FakePlatform::new()
    };

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::Installed);
}

#[test]
fn lingering_worker_defers_and_restarts_the_working_version() {
    let fixture = Fixture::new();
    let worker = fixture.install.join("resources").join("evb-engine.exe");
    let platform = FakePlatform::new();
    *platform.residual.borrow_mut() = vec![vec![worker]; 1000];
    let selector = FakeSelector::new(UNENROLLED);

    let outcome = fixture.run(&platform, &selector);

    assert_eq!(
        outcome,
        Outcome::Deferred {
            reason: "evb-engine.exe is still running from the installation".to_owned(),
            problem: Problem::StillRunning,
            relaunched: true
        }
    );
    assert!(!platform.ran_installer());
    assert!(!selector.stage_alive.get());
}

#[test]
fn worker_that_exits_within_the_wait_lets_the_install_proceed() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    *platform.residual.borrow_mut() = vec![vec![
        fixture.install.join("resources").join("evb-engine.exe"),
    ]];

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::Installed);
}

#[test]
fn an_update_ends_the_mcp_proxies_that_hold_the_folder() {
    // Also when a client starts its proxy anew each time: setup ends that one.
    for more in [0, 1, 1000] {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();
        platform.proxies.set((2, more));

        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        assert_eq!(outcome, Outcome::Installed, "{more}");
        assert!(platform.ran_installer());
    }
}

#[test]
fn a_proxy_reconnecting_before_the_lock_probe_does_not_defer_the_update() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    platform.proxies.set((1, 1000));
    platform.proxy_starts_before_lock.set(true);

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::Installed);
    assert!(platform.ran_installer());
}

#[test]
fn locked_executable_defers_installation() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    platform.locked.set(Some(APP_EXECUTABLE));

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(
        outcome,
        Outcome::Deferred {
            reason: format!("{APP_EXECUTABLE} is still in use"),
            problem: Problem::StillRunning,
            relaunched: true
        }
    );
    assert!(!platform.ran_installer());
}

#[test]
fn failed_installer_starts_the_working_version_again() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        installer_exit: InstallerExit::Code(2),
        ..FakePlatform::new()
    };

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(
        outcome,
        Outcome::InstallerFailed {
            code: 2,
            relaunched: true
        }
    );
    assert_eq!(
        *platform.events.borrow(),
        ["wait-app", "run-installer", "launch"]
    );
}

/// The app is closed by then, so a window of the launcher is all the user can see.
#[test]
fn an_update_that_leaves_the_app_closed_says_so() {
    let with_exit = |installer_exit| FakePlatform {
        installer_exit,
        ..FakePlatform::new()
    };
    for (platform, notice) in [
        (FakePlatform::new(), None),
        // The old version is back and shows its own notice.
        (with_exit(InstallerExit::Code(32)), None),
        (
            FakePlatform {
                loses: Some("worker.dll"),
                ..with_exit(InstallerExit::Code(2))
            },
            Some("The update was interrupted."),
        ),
        // Setup may still replace files.
        (
            with_exit(InstallerExit::TreeUnconfirmed(2)),
            Some("The setup of the update has not finished yet."),
        ),
        (
            with_exit(InstallerExit::TimedOut),
            Some("The setup of the update has not finished yet."),
        ),
        // Nothing is known of what it started, so the old app must not open.
        (
            with_exit(InstallerExit::UntrackedCode(2)),
            Some("The setup of the update has not finished yet."),
        ),
        (
            with_exit(InstallerExit::UntrackedCode(32)),
            Some("The setup of the update has not finished yet."),
        ),
        // Setup refused before it could start changing the installation.
        (with_exit(InstallerExit::UntrackedCode(1223)), None),
        (with_exit(InstallerExit::UntrackedCode(1245)), None),
        (with_exit(InstallerExit::UntrackedCode(1260)), None),
        (
            with_exit(InstallerExit::TreeUnconfirmed(1245)),
            Some("The setup of the update has not finished yet."),
        ),
        (
            FakePlatform {
                fail_launch: true,
                ..with_exit(InstallerExit::Code(1245))
            },
            Some(
                "Windows could not identify or open your signed-in account. Sign out and sign in again. If this persists, contact your administrator.",
            ),
        ),
        (
            with_exit(InstallerExit::Code(3010)),
            Some("The update is only complete after a restart."),
        ),
        (
            FakePlatform {
                fail_launch: true,
                ..FakePlatform::new()
            },
            Some("The update was installed, but the new version did not start."),
        ),
        (
            FakePlatform {
                fail_launch: true,
                ..with_exit(InstallerExit::Code(32))
            },
            Some("The update was not installed."),
        ),
    ] {
        let fixture = Fixture::new();
        fs::write(fixture.install.join("worker.dll"), b"worker").unwrap();

        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        let notices = platform.notices.borrow();
        assert_eq!(notices.is_empty(), notice.is_none(), "{outcome:?}");
        assert_eq!(
            platform.launches.borrow().len(),
            usize::from(notice.is_none())
        );
        if let Some(notice) = notice {
            assert!(notices[0].starts_with(notice), "{notices:?}");
        }
    }
}

/// The app has closed, and nothing says which one it was.
#[test]
fn an_update_that_cannot_begin_says_so_and_starts_nothing() {
    for (case, spoil) in [
        (
            "no handoff",
            (|staging| fs::remove_file(staging.join(HANDOFF_FILE)).unwrap()) as fn(&Path),
        ),
        ("no JSON", |staging| {
            fs::write(staging.join(HANDOFF_FILE), "{").unwrap()
        }),
        ("no lock", |staging| {
            fs::create_dir(staging.join(LOCK_FILE)).unwrap()
        }),
        ("no folder", |staging| fs::remove_dir_all(staging).unwrap()),
    ] {
        let fixture = Fixture::new();
        spoil(&fixture.staging);
        let platform = FakePlatform::new();

        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        assert!(
            matches!(outcome, Outcome::Rejected { .. }),
            "{case}: {outcome:?}"
        );
        let notices = platform.notices.borrow();
        assert_eq!(notices.len(), 1, "{case}");
        assert!(
            notices[0].starts_with("The update did not start."),
            "{notices:?}"
        );
        assert!(platform.launches.borrow().is_empty() && !platform.ran_installer());
    }
}

#[test]
fn a_path_leaves_the_launcher_without_the_verbatim_prefix() {
    let long = |prefix: &str, length| format!("{prefix}{}", "a".repeat(length - prefix.len()));
    for (path, plain) in [
        (
            r"C:\Users\Тест\setup.exe".to_owned(),
            Some(r"C:\Users\Тест\setup.exe".to_owned()),
        ),
        (
            r"\\?\C:\Users\Тест\setup.exe".into(),
            Some(r"C:\Users\Тест\setup.exe".into()),
        ),
        (
            r"\\?\UNC\server\share\setup.exe".into(),
            Some(r"\\server\share\setup.exe".into()),
        ),
        (
            r"\\server\share\setup.exe".into(),
            Some(r"\\server\share\setup.exe".into()),
        ),
        (r"\\?\Volume{0}\setup.exe".into(), None),
        // Windows takes 259 characters without the prefix.
        (long(r"\\?\C:\", 263), Some(long(r"C:\", 259))),
        (long(r"\\?\C:\", 264), None),
    ] {
        let found = plain_form(Path::new(&path)).ok();
        assert_eq!(found, plain.map(PathBuf::from), "{path}");
    }
    // It has to lead to the same file: Windows drops a dot at the end of a name.
    #[cfg(windows)]
    {
        let root = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let (plain, dotted) = (root.join("setup"), root.join("setup."));
        fs::write(&plain, "one").unwrap();
        assert!(plain_path(&dotted).is_err());
        fs::write(&dotted, "another").unwrap();
        assert!(plain_path(&dotted).is_err());
        let found = plain_path(&plain).unwrap();
        assert!(!found.to_str().unwrap().starts_with(r"\\"));
        assert_eq!(fs::canonicalize(found).unwrap(), plain);
    }
    // Setup works from a network folder, but the app cannot be in one.
    assert!(installer_directory(Path::new(r"\\?\UNC\server\share\app")).is_err());
}

/// The old app opens again and offers the download by hand.
#[test]
fn a_setup_whose_path_windows_cannot_start_is_not_run() {
    let mut fixture = Fixture::new();
    let deep = fixture.staging.join("a".repeat(150)).join("b".repeat(150));
    let deep = fs::canonicalize(&fixture.staging)
        .unwrap()
        .join(deep.strip_prefix(&fixture.staging).unwrap());
    fs::create_dir_all(&deep).unwrap();
    for name in [LAUNCHER_EXECUTABLE.to_owned(), installer_name()] {
        fs::copy(fixture.staging.join(&name), deep.join(&name)).unwrap();
    }
    fixture.staging = deep;
    fixture.write_handoff(serde_json::json!({}));
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert!(!platform.ran_installer());
    assert_eq!(outcome.problem(), Some(Problem::ByHand), "{outcome:?}");
    assert_eq!(platform.launches.borrow().len(), 1);
    assert!(platform.notices.borrow().is_empty());
}

#[test]
fn the_result_names_what_was_in_the_way() {
    for (code, problem) in [
        (32, "still-running"),
        (112, "no-space"),
        (1223, "not-authorized"),
        (1245, "needs-sign-in"),
        (1260, "needs-administrator"),
        (2, "other"),
    ] {
        let fixture = Fixture::new();
        let platform = FakePlatform {
            installer_exit: InstallerExit::Code(code),
            ..FakePlatform::new()
        };

        fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        let result = fixture.result();
        assert_eq!(result["outcome"], "installer-failed");
        assert_eq!(result["relaunched"], true);
        assert_eq!(result["problem"], problem, "{code}");
    }
}

/// The app finds out from it whether a newer version came another way since.
#[test]
fn every_result_names_the_version_that_was_to_be_installed() {
    let with_exit = |installer_exit| FakePlatform {
        installer_exit,
        ..FakePlatform::new()
    };
    let missing_app = FakePlatform::new();
    *missing_app.attempts.borrow_mut() = vec![Attempt::new(InstallerExit::Code(0), None)];
    let ready = || FakeSelector::new(UNENROLLED);
    let refusing = |refusal| FakeSelector::refusing(refusal);
    for (platform, selector, expected) in [
        (FakePlatform::new(), ready(), "installed"),
        (
            FakePlatform {
                app: AppExit::StillRunning,
                ..FakePlatform::new()
            },
            ready(),
            "deferred",
        ),
        (
            FakePlatform::new(),
            refusing(Refusal::Unavailable("offline".to_owned())),
            "deferred",
        ),
        (
            FakePlatform::new(),
            refusing(Refusal::Integrity("other bytes".to_owned())),
            "rejected",
        ),
        (
            with_exit(InstallerExit::Code(2)),
            ready(),
            "installer-failed",
        ),
        (
            with_exit(InstallerExit::Code(3010)),
            ready(),
            "reboot-required",
        ),
        (
            with_exit(InstallerExit::TimedOut),
            ready(),
            "installer-still-running",
        ),
        (missing_app, ready(), "recovery-required"),
        (
            FakePlatform {
                fail_launch: true,
                ..FakePlatform::new()
            },
            ready(),
            "installed-unverified",
        ),
    ] {
        let fixture = Fixture::new();
        fixture.run(&platform, &selector);
        let result = fixture.result();
        assert_eq!(result["outcome"], expected);
        assert_eq!(result["version"], VERSION, "{expected}");
    }
}

#[test]
fn another_version_than_the_one_asked_for_is_not_installed() {
    let fixture = Fixture::new();
    fixture.write_handoff(serde_json::json!({ "version": "0.1.1" }));
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert!(matches!(outcome, Outcome::Rejected { .. }), "{outcome:?}");
    assert!(!platform.ran_installer());
}

#[test]
fn reboot_request_leaves_the_app_closed() {
    for code in [3010, 1641] {
        let fixture = Fixture::new();
        let platform = FakePlatform {
            installer_exit: InstallerExit::Code(code),
            ..FakePlatform::new()
        };

        let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

        assert_eq!(outcome, Outcome::RebootRequired { code });
        assert!(platform.launches.borrow().is_empty());
    }
}

#[test]
fn installer_that_outlives_the_wait_is_left_alone() {
    let fixture = Fixture::new();
    let platform = FakePlatform {
        installer_exit: InstallerExit::TimedOut,
        ..FakePlatform::new()
    };

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::InstallerStillRunning);
    assert!(platform.launches.borrow().is_empty());
}

#[test]
fn second_launcher_on_the_same_staging_directory_is_busy() {
    let fixture = Fixture::new();
    let held = File::create(fixture.staging.join(LOCK_FILE)).unwrap();
    held.lock().unwrap();
    let platform = FakePlatform::new();

    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));

    assert_eq!(outcome, Outcome::Busy);
    assert!(platform.events.borrow().is_empty());
    assert!(!fixture.staging.join(RESULT_FILE).exists());
    drop(held);

    // Once released, a retry runs normally.
    let outcome = fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(outcome, Outcome::Installed);
}

#[test]
fn nsis_directory_argument_is_last_unquoted_and_local() {
    assert_eq!(
        nsis_arguments(
            r"C:\Users\Тест User\AppData\Local\Programs\evb-viewer",
            Scope::ThisUser
        ),
        [
            "--updated".to_owned(),
            "/currentuser".to_owned(),
            "/S".to_owned(),
            r"/D=C:\Users\Тест User\AppData\Local\Programs\evb-viewer".to_owned()
        ]
    );
    assert_eq!(
        installer_directory(Path::new(r"\\?\D:\Apps\EVB Viewer")).unwrap(),
        r"D:\Apps\EVB Viewer"
    );
    assert!(installer_directory(Path::new(r"\\?\UNC\server\share\EVB Viewer")).is_err());
    assert!(installer_directory(Path::new(r"\\server\share\EVB Viewer")).is_err());
}

#[test]
fn installation_containment_ignores_case_separators_and_prefixes() {
    let path_is_inside = |path: &str, dir: &str| installation_image(path.into(), dir).is_some();
    let dir = r"\\?\C:\Users\Тест\AppData\Local\Programs\EVB Viewer";
    assert!(path_is_inside(
        r"c:\users\тест\appdata\local\programs\evb viewer\resources\evb-engine.exe",
        dir
    ));
    assert!(path_is_inside(
        r"C:/Users/Тест/AppData/Local/Programs/EVB Viewer/EVB Viewer.exe",
        dir
    ));
    assert!(!path_is_inside(
        r"C:\Users\Тест\AppData\Local\Programs\EVB Viewer Next\EVB Viewer.exe",
        dir
    ));
    assert!(!path_is_inside(
        r"C:\Users\Тест\Downloads\EVB Viewer.exe",
        dir
    ));
    assert!(!path_is_inside(dir, dir));
}

#[cfg(unix)]
#[test]
fn installation_containment_resolves_an_alias_in_the_reported_image() {
    // Model the two spellings returned by Windows for a process started
    // under an 8.3 temp path. The installation is already canonical.
    let fixture = Fixture::new();
    let dir = fixture.canonical_install();
    let alias = fixture._root.path().join("PROGRA~1");
    std::os::unix::fs::symlink(dir.parent().unwrap(), &alias).unwrap();
    let image = alias.join("EVB Viewer").join(APP_EXECUTABLE);
    assert_eq!(
        installation_image(image, dir.to_str().unwrap()),
        Some(dir.join(APP_EXECUTABLE))
    );
    let other = alias.join("EVB Viewer Next");
    fs::create_dir(&other).unwrap();
    fs::write(other.join(APP_EXECUTABLE), b"another app").unwrap();
    assert!(installation_image(other.join(APP_EXECUTABLE), dir.to_str().unwrap()).is_none());
}

#[test]
fn common_name_allows_the_release_policys_literal_comma() {
    let signer = "Éditions EVB, Inc.";
    let platform = FakePlatform {
        signer,
        ..FakePlatform::new()
    };
    let policy = PublisherPolicy::WindowsAuthenticode { publisher: signer };
    let verifier = AuthenticodeVerifier {
        platform: &platform,
    };
    assert_eq!(
        verifier
            .verify(Path::new("setup.exe"), Path::new("scratch"), &policy)
            .unwrap(),
        signer
    );
}

#[test]
fn a_locked_worker_resource_or_another_app_instance_prevents_install() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.install.join("resources")).unwrap();
    fs::write(fixture.install.join("resources/worker.dll"), b"locked").unwrap();
    let platform = FakePlatform::new();
    platform.locked.set(Some("worker.dll"));
    let selector = FakeSelector::new(UNENROLLED);
    let outcome = fixture.run(&platform, &selector);
    assert!(
        matches!(outcome, Outcome::Deferred { ref reason, .. } if reason.contains("worker.dll"))
    );
    assert!(!platform.ran_installer());

    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    *platform.residual.borrow_mut() = vec![vec![fixture.install.join(APP_EXECUTABLE)]; 1000];
    let outcome = fixture.run(&platform, &selector);
    assert!(matches!(
        outcome,
        Outcome::Deferred {
            relaunched: false,
            ..
        }
    ));
    assert!(!platform.ran_installer());
    assert!(platform.launches.borrow().is_empty());
    assert!(platform.notices.borrow().is_empty(), "the app is open");
}

#[cfg(feature = "fixture")]
#[path = "selector/server.rs"]
mod server;

/// Run with EVB_APP_VERSION=0.1.699 for the upgrade and bad REST digest
/// cases. The same test without a build version must stop before any request.
#[cfg(feature = "fixture")]
#[test]
fn real_selector_rechecks_the_build_version_and_independent_rest_digest() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use evb_updater::{Arch, Os, Target, Updater, fixture::FixtureConfig};
    use serde_json::json;
    use server::{Response, Server};
    use sha2::{Digest, Sha256, Sha512};

    let sha256 = |input: &[u8]| -> String {
        Sha256::digest(input)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let server = Server::new();
    let selector = Updater::fixture(FixtureConfig {
        origin: server.origin.clone(),
        ca_der: server.ca.clone(),
        target: Target {
            os: Os::Windows,
            arch: Arch::X64,
        },
        policy: UNENROLLED,
        channel: evb_updater::Channel::Nightly,
        native_only: false,
    })
    .unwrap();
    let tag = format!("next-v{VERSION}");
    let name = installer_name();
    let bytes = b"MZ staged installer";
    let sha512 = STANDARD.encode(Sha512::digest(bytes));
    let feed = format!(
        "version: {VERSION}\nfiles:\n  - url: {name}\n    sha512: {sha512}\n    size: {}\npath: {name}\nsha512: {sha512}\n",
        bytes.len()
    );
    let metadata = "next-win-x64.yml";
    let download = format!("/gh/evb0110/evb-viewer/releases/download/{tag}");
    let rest = format!("/api/repos/evb0110/evb-viewer/releases/tags/{tag}");
    server.set("/landing/api/releases/latest", Response::status(503));
    server.set(
        "/landing/api/releases/next",
        Response::ok(json!({"release":{"tag":tag}}).to_string()),
    );
    server.redirect(&format!("{download}/{metadata}"), 302, "/assets/feed");
    server.set("/assets/feed", Response::ok(feed.as_bytes()));
    for valid in [true, false] {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();
        // The stage names a setup by the digest that the release gives for it.
        let claimed = if valid {
            Sha256::digest(bytes).into()
        } else {
            [0; 32]
        };
        fs::rename(
            fixture.staging.join(&name),
            fixture.staging.join(evb_updater::staged_setup(&claimed)),
        )
        .unwrap();
        let assets = [(metadata, feed.as_bytes()), (name.as_str(), bytes.as_slice())].map(|(asset, content)| {
            let digest = if !valid && asset == name { "0".repeat(64) } else { sha256(content) };
            json!({"name": asset, "size": content.len(), "state": "uploaded", "digest": format!("sha256:{digest}"),
                "browser_download_url": format!("{}{download}/{asset}", server.origin)})
        });
        server.set(
            &rest,
            Response::ok(
                json!({"tag_name":tag,"draft":false,"prerelease":true,"assets":assets}).to_string(),
            ),
        );
        let receipt = json!({"schema":1,"tag":format!("v{VERSION}"),"artifact":name,"size":bytes.len(),
            "sha256":sha256(bytes),"sha512":sha512});
        fs::write(fixture.staging.join("stage.json"), receipt.to_string()).unwrap();
        let outcome = fixture.run(&platform, &selector);
        match ReleaseTag::this_build() {
            None => {
                assert!(
                    matches!(
                        outcome,
                        Outcome::Rejected {
                            discarded: false,
                            ..
                        }
                    ),
                    "{outcome:?}"
                );
                assert!(server.requests().is_empty());
            }
            Some(running) if running >= ReleaseTag::parse_version(VERSION).unwrap() => {
                assert!(
                    matches!(
                        outcome,
                        Outcome::Rejected {
                            discarded: true,
                            ..
                        }
                    ),
                    "{outcome:?}"
                );
                assert!(server.requests().is_empty());
            }
            Some(_) if valid => {
                assert_eq!(outcome, Outcome::Installed);
                assert!(platform.ran_installer());
                assert!(server.requests().iter().any(|(path, headers)| {
                    path == "/landing/api/releases/next"
                        && headers
                            .contains("evb_release_cohort=07070707-0707-4707-8707-070707070707")
                }));
                assert!(platform.verified.borrow().is_empty());
                continue;
            }
            Some(_) => {
                assert!(
                    matches!(
                        outcome,
                        Outcome::Rejected {
                            discarded: true,
                            ..
                        }
                    ),
                    "{outcome:?}"
                );
                assert!(!fixture.staging.join(&name).exists());
                assert_eq!(
                    server
                        .requests()
                        .iter()
                        .filter(|(path, _)| *path == rest)
                        .count(),
                    2
                );
            }
        }
        assert!(!platform.ran_installer());
    }
}

#[test]
fn failed_install_with_missing_app_rechecks_and_retries_once() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    *platform.attempts.borrow_mut() = vec![
        Attempt::new(InstallerExit::Code(2), None),
        Attempt::new(InstallerExit::Code(0), Some(b"new app")),
    ];
    let selector = FakeSelector::new(ENROLLED);
    assert_eq!(fixture.run(&platform, &selector), Outcome::Installed);
    assert_eq!(platform.installer_args.borrow().len(), 2);
    assert_eq!(selector.requests.borrow().len(), 2);
    assert_eq!(
        platform
            .verified
            .borrow()
            .iter()
            .filter(|p| p.ends_with(installer_name()))
            .count(),
        2
    );
    assert_eq!(platform.launches.borrow().len(), 1);
}

#[test]
fn second_failed_install_keeps_stage_and_stops() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    *platform.attempts.borrow_mut() = vec![
        Attempt::new(InstallerExit::Code(2), None),
        Attempt::new(InstallerExit::Code(3), None),
        Attempt::new(InstallerExit::Code(0), Some(b"new app")),
    ];
    let selector = FakeSelector::new(UNENROLLED);
    fixture.run(&platform, &selector);
    assert_eq!(platform.installer_args.borrow().len(), 2);
    assert_eq!(selector.requests.borrow().len(), 2);
    assert!(platform.launches.borrow().is_empty());
    assert!(fixture.staging.join(installer_name()).is_file());
    assert_eq!(fixture.result()["outcome"], "recovery-required");
    assert_eq!(fixture.result()["attempts"], 2);
    assert_eq!(fixture.result()["code"], 3);
    assert!(
        fixture.result()["installer"]
            .as_str()
            .unwrap()
            .ends_with(&installer_name())
    );
}

#[test]
fn changed_staged_bytes_are_never_retried_or_offered() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    let mut attempt = Attempt::new(InstallerExit::Code(2), None);
    attempt.tamper = true;
    platform.attempts.borrow_mut().push(attempt);
    let selector = FakeSelector::new(UNENROLLED);
    fixture.run(&platform, &selector);
    assert_eq!(platform.installer_args.borrow().len(), 1);
    assert_eq!(selector.requests.borrow().len(), 2);
    assert_eq!(fixture.result()["outcome"], "recovery-required");
    assert!(fixture.result()["installer"].is_null());
}

#[test]
fn newly_started_process_blocks_retry_even_if_app_is_missing() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    let mut attempt = Attempt::new(InstallerExit::Code(2), None);
    attempt.starts_app = true;
    platform.attempts.borrow_mut().push(attempt);
    fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(platform.installer_args.borrow().len(), 1);
    assert!(platform.launches.borrow().is_empty());
    assert_eq!(fixture.result()["outcome"], "recovery-required");
}

#[test]
fn retry_timeout_is_left_running_and_not_repeated() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    *platform.attempts.borrow_mut() = vec![
        Attempt::new(InstallerExit::Code(2), None),
        Attempt::new(InstallerExit::TimedOut, None),
    ];
    fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(fixture.result()["outcome"], "recovery-required");
    assert_eq!(fixture.result()["attempts"], 2);
    assert!(
        fixture.result()["installer"]
            .as_str()
            .unwrap()
            .ends_with(&installer_name())
    );
    assert_eq!(platform.installer_args.borrow().len(), 2);
    assert!(platform.launches.borrow().is_empty());
}

#[test]
fn failed_job_or_live_child_blocks_retry() {
    for exit in [
        InstallerExit::UntrackedCode(2),
        InstallerExit::TreeUnconfirmed(2),
    ] {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();
        platform
            .attempts
            .borrow_mut()
            .push(Attempt::new(exit, None));
        let selector = FakeSelector::new(UNENROLLED);
        fixture.run(&platform, &selector);
        assert_eq!(platform.installer_args.borrow().len(), 1);
        assert_eq!(selector.requests.borrow().len(), 1);
        assert_eq!(fixture.result()["outcome"], "recovery-required");
        assert!(
            fixture.result()["installer"]
                .as_str()
                .unwrap()
                .ends_with(&installer_name())
        );
        assert!(fixture.staging.join(installer_name()).is_file());
    }
}

#[test]
fn retry_publisher_refusal_blocks_retry_and_manual_offer() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    platform
        .attempts
        .borrow_mut()
        .push(Attempt::new(InstallerExit::Code(2), None));
    let mut selector = FakeSelector::new(ENROLLED);
    selector.retry_refusal = Some(Refusal::Publisher("wrong publisher".into()));
    fixture.run(&platform, &selector);
    assert_eq!(platform.installer_args.borrow().len(), 1);
    assert_eq!(selector.requests.borrow().len(), 2);
    assert_eq!(fixture.result()["outcome"], "recovery-required");
    assert!(fixture.result()["installer"].is_null());
}

#[test]
fn first_timeout_with_missing_app_keeps_setup_and_notifies_without_retry() {
    let fixture = Fixture::new();
    let platform = FakePlatform::new();
    platform
        .attempts
        .borrow_mut()
        .push(Attempt::new(InstallerExit::TimedOut, None));
    fixture.run(&platform, &FakeSelector::new(UNENROLLED));
    assert_eq!(platform.installer_args.borrow().len(), 1);
    assert!(platform.launches.borrow().is_empty());
    assert_eq!(fixture.result()["outcome"], "recovery-required");
    assert_eq!(fixture.result()["attempts"], 1);
    assert!(
        fixture.result()["installer"]
            .as_str()
            .unwrap()
            .ends_with(&installer_name())
    );
}

#[test]
fn successful_setup_with_missing_executable_notifies_without_retry() {
    for after_retry in [false, true] {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();
        if after_retry {
            platform
                .attempts
                .borrow_mut()
                .push(Attempt::new(InstallerExit::Code(2), None));
        }
        platform
            .attempts
            .borrow_mut()
            .push(Attempt::new(InstallerExit::Code(0), None));
        fixture.run(&platform, &FakeSelector::new(UNENROLLED));
        let attempts = if after_retry { 2 } else { 1 };
        assert_eq!(platform.installer_args.borrow().len(), attempts);
        assert!(platform.launches.borrow().is_empty());
        let result = fixture.result();
        assert_eq!(result["outcome"], "recovery-required");
        assert_eq!(result["attempts"], attempts);
        assert_eq!(result["code"], 0);
        assert!(
            result["installer"]
                .as_str()
                .unwrap()
                .ends_with(&installer_name())
        );
    }
    for code in [3010, 1641] {
        let fixture = Fixture::new();
        let platform = FakePlatform::new();
        platform
            .attempts
            .borrow_mut()
            .push(Attempt::new(InstallerExit::Code(code), None));
        assert_eq!(
            fixture.run(&platform, &FakeSelector::new(UNENROLLED)),
            Outcome::RebootRequired { code }
        );
        assert_eq!(platform.installer_args.borrow().len(), 1);
        assert!(platform.launches.borrow().is_empty());
    }
}
