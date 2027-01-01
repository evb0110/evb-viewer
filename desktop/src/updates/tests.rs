//! Exercise the app owner against the real selector, file locks and health
//! records. Only the HTTPS origin and the final OS handoff are test doubles.
use super::*;
use base64::Engine as _;
use evb_updater::fixture::FixtureConfig;
use evb_updater::health::{CandidateHealth, FEED_SILENCE_FILE, LEGACY_MARKER_FILE};
use evb_updater::successor::{Native, Open, Place};
use evb_updater::windows::{
    HANDOFF_FILE, Handoff, HandoffChannel, Installation, LAUNCHER_EXECUTABLE, LOCK_FILE,
    RESULT_FILE,
};
use evb_updater::{Arch, Os, StageLock, Target};
use sha2::{Digest, Sha256, Sha512};
use std::fs::{self, File};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tempfile::TempDir;

#[path = "../../updater/tests/selector/server.rs"]
mod server;
use server::{Response, Server};

#[cfg(target_os = "linux")]
#[path = "tests/linux.rs"]
mod linux_handoff;

/// How the website says that a feed has no release.
fn none_eligible() -> Response {
    Response::status(503).header("x-evb-release-catalog", "none-eligible")
}

const COHORT: &str = "0f3c-11aa-22bb-33cc";
const LATEST: &str = "/landing/api/releases/next";
const ARTIFACT: &str = "EVB-Viewer-Next-0.1.631-nightly.20261220.2-x64-setup.exe";
/// The name of a setup with [`BYTES`] in the stage.
fn staged() -> String {
    evb_updater::staged_setup(&Sha256::digest(BYTES).into())
}

const TEAM: &str = "TEST000001";
const BYTES: &[u8] = b"non-executable fixture";

const VERSION: &str = "0.1.631-nightly.20261220.2";
const NEWER: &str = "0.1.631-nightly.20261220.3";

fn feed() -> Server {
    let server = Server::new();
    publish(&server, VERSION);
    server
}

fn installer(version: &str) -> String {
    format!("EVB-Viewer-Next-{version}-x64-setup.exe")
}

/// Publishes a complete release and makes it the one Landing selects.
fn publish(server: &Server, version: &str) {
    let tag = format!("next-v{version}");
    let artifact = installer(version);
    let names = ["next-win-x64.yml", artifact.as_str()];
    publish_as(server, version, &tag, LATEST, names, &[]);
}

fn publish_as(
    server: &Server,
    version: &str,
    tag: &str,
    landing: &str,
    [feed, artifact]: [&str; 2],
    more: &[&str],
) {
    let digest = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(BYTES));
    let metadata = format!(
        "version: {version}\nfiles:\n  - url: {artifact}\n    sha512: {digest}\n    size: {}\npath: {artifact}\nsha512: {digest}\n",
        BYTES.len()
    );
    let asset = |name: &str, bytes: &[u8]| {
        let path = format!("/gh/evb0110/evb-viewer/releases/download/{tag}/{name}");
        // The feed has one name in every release, the installer has not.
        let target = if name == artifact {
            format!("/assets/{name}")
        } else {
            format!("/assets/{version}/{name}")
        };
        server.redirect(&path, 302, &target);
        server.set(&target, Response::ok(bytes));
        serde_json::json!({
            "name": name, "size": bytes.len(), "state": "uploaded",
            "digest": format!("sha256:{}", Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>()),
            "browser_download_url": format!("{}{path}", server.origin),
        })
    };
    let mut assets = vec![asset(feed, metadata.as_bytes()), asset(artifact, BYTES)];
    assets.extend(more.iter().map(|name| {
        let image = name.ends_with(".dmg");
        asset(name, if image { BYTES } else { b"{}" })
    }));
    let record = serde_json::json!({
        "tag_name": tag, "draft": false, "prerelease": version.contains("-nightly."), "assets": assets,
    });
    server.set(
        &format!("/api/repos/evb0110/evb-viewer/releases/tags/{tag}"),
        Response::ok(record.to_string()),
    );
    server.set(
        landing,
        Response::ok(serde_json::json!({"release":{"tag":tag}}).to_string()).header(
            "Set-Cookie",
            &format!("evb_release_cohort={COHORT}; Secure"),
        ),
    );
}

fn requested(server: &Server, version: &str) -> bool {
    let name = installer(version);
    server
        .requests()
        .iter()
        .any(|(url, _)| url.ends_with(&name))
}

fn offered(probe: &Arc<Probe>, server: &Server) -> Box<Updates> {
    let mut app = probe.start(server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    app
}

fn release(version: &str) -> ReleaseTag {
    ReleaseTag::parse_version(version).unwrap()
}

fn updater(server: &Server) -> Result<Updater, Refusal> {
    updater_of(server, Channel::Nightly)
}

fn updater_of(server: &Server, channel: Channel) -> Result<Updater, Refusal> {
    let target = Target {
        os: Os::Windows,
        arch: Arch::X64,
    };
    updater_for(server, channel, target, PublisherPolicy::WindowsUnenrolled)
}

/// Only a Mac has the way through an administrator.
fn mac_updater(server: &Server, channel: Channel) -> Result<Updater, Refusal> {
    let target = Target {
        os: Os::MacOs,
        arch: Arch::Arm64,
    };
    let policy = PublisherPolicy::MacDeveloperId {
        team_id: TEAM,
        bundle_id: "com.evb.viewer.next",
    };
    updater_for(server, channel, target, policy)
}

fn updater_for(
    server: &Server,
    channel: Channel,
    target: Target,
    policy: PublisherPolicy,
) -> Result<Updater, Refusal> {
    Updater::fixture(FixtureConfig {
        origin: server.origin.clone(),
        ca_der: server.ca.clone(),
        target,
        policy,
        channel,
        native_only: channel == Channel::Stable,
    })
}

/// Publishes a release with an update file and a disk image for the Mac.
fn publish_mac(server: &Server, version: &str, native: bool) {
    let next = version.contains("nightly");
    let (tag, landing, feed, product) = if next {
        (
            format!("next-v{version}"),
            LATEST,
            "next-mac.yml",
            "EVB-Viewer-Next",
        )
    } else {
        (
            format!("v{version}"),
            "/landing/api/releases/latest",
            "latest-mac.yml",
            "EVB-Viewer",
        )
    };
    let archive = format!("{product}-{version}-arm64.zip");
    let image = format!("{product}-{version}-arm64.dmg");
    let mut more = vec![image.as_str()];
    if native {
        more.push("evb-viewer-native.json");
    }
    publish_as(server, version, &tag, landing, [feed, &archive], &more);
}

fn requests_of(server: &Server, end: &str) -> usize {
    let requests = server.requests();
    let files = requests.iter().filter(|(url, _)| url.ends_with(end));
    files.filter(|(url, _)| url.starts_with("/assets/")).count()
}

struct Probe {
    root: TempDir,
    dir: PathBuf,
    releases: Arc<AtomicUsize>,
    cleanup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    confirmed: AtomicUsize,
    reported: AtomicUsize,
    disk_full: AtomicBool,
    refuse: AtomicBool,
    previous: Mutex<Option<PreviousHandoff>>,
    /// The version that `previous` is about.
    attempted: Mutex<Option<&'static str>>,
    /// What `prepare` does instead of preparing, as the macOS helper can.
    unprepared: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Why the system refuses, as polkit and dpkg can.
    blocked: Mutex<Option<Problem>>,
    /// Why this installation cannot take any version.
    obstacle: Mutex<Option<Blocked>>,
    /// The installer of the copy that this user has alone.
    for_me: Mutex<Option<Arc<Probe>>>,
    newer_copy: Mutex<Option<&'static str>>,
    copy_did_not_start: AtomicBool,
    /// Where an administrator installs the image by hand.
    by_hand: Mutex<Option<Arc<Computer>>>,
    /// Where they do it without the image, which would put it elsewhere.
    folder: Mutex<Option<PathBuf>>,
}

impl Probe {
    fn new() -> Arc<Self> {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("staging");
        Arc::new(Self {
            root,
            dir,
            releases: Arc::default(),
            cleanup: Mutex::default(),
            confirmed: AtomicUsize::new(0),
            reported: AtomicUsize::new(0),
            disk_full: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            previous: Mutex::default(),
            attempted: Mutex::new(Some(VERSION)),
            unprepared: Mutex::default(),
            blocked: Mutex::default(),
            obstacle: Mutex::default(),
            for_me: Mutex::default(),
            newer_copy: Mutex::default(),
            copy_did_not_start: AtomicBool::new(false),
            by_hand: Mutex::default(),
            folder: Mutex::default(),
        })
    }

    fn settings(&self) -> Settings {
        Settings {
            profile_dir: self.root.path().to_owned(),
            channel: Channel::Nightly,
            cohort: None,
            notices: Notices::default(),
        }
    }

    fn store(&self) -> HealthStore {
        HealthStore::new(self.settings().profile_dir)
    }

    fn start(self: &Arc<Self>, server: &Server, version: &str) -> Box<Updates> {
        self.start_with(updater(server), version)
    }

    fn start_with(
        self: &Arc<Self>,
        updater: Result<Updater, Refusal>,
        version: &str,
    ) -> Box<Updates> {
        let launch = Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version(version)),
            self.settings(),
            || updater,
            || Ok(self.clone()),
        );
        let Launch::Run(app) = launch else {
            panic!("unexpected yield")
        };
        app
    }

    fn uncharged(&self) {
        assert!(!self.store().legacy_marker_path().exists());
        assert_eq!(self.releases.load(Ordering::SeqCst), 0);
    }
}

impl PublisherVerifier for Probe {
    fn verify(&self, _: &Path, _: &Path, _: &PublisherPolicy) -> Result<String, String> {
        panic!("the unenrolled test policy uses independent digests")
    }
}

impl Installer for Probe {
    fn dir(&self) -> &Path {
        &self.dir
    }
    fn verifier(&self) -> &dyn PublisherVerifier {
        self
    }
    fn obstacle(&self, _: &ReleaseTag) -> Option<Blocked> {
        self.obstacle.lock().unwrap().clone()
    }
    fn for_this_user(&self) -> Option<Arc<dyn Installer>> {
        Some(self.for_me.lock().unwrap().clone()?)
    }
    fn with_administrator(&self) -> Option<Arc<dyn Installer>> {
        let computer = self.by_hand.lock().unwrap().clone()?;
        Some(Arc::new(successor::ByHand(computer)))
    }
    fn folder(&self) -> Option<PathBuf> {
        self.folder.lock().unwrap().clone()
    }
    fn newer_copy(&self) -> Option<Native> {
        let version = (*self.newer_copy.lock().unwrap())?;
        Some(Native {
            app: self.root.path().join("own copy"),
            version: Some(release(version)),
        })
    }
    fn did_not_start(&self, _: &Path) -> bool {
        self.copy_did_not_start.load(Ordering::SeqCst)
    }
    fn start(&self, _: &Path, _: &ReleaseTag, _: &Attempt) -> Result<Release, Blocked> {
        let releases = self.releases.clone();
        Ok(Box::new(move || {
            releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
    }
    fn running(&self) -> bool {
        false
    }
    fn read(&self, _: &ReleaseTag) -> Result<Settled, String> {
        let attempted = self.attempted.lock().unwrap();
        let attempted = attempted.and_then(ReleaseTag::parse_version);
        let previous = self.previous.lock().unwrap().take();
        Ok(Settled {
            previous,
            attempted,
            told: false,
        })
    }

    fn confirm(&self, running: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        assert_eq!(running.version(), VERSION);
        self.confirmed.fetch_add(1, Ordering::SeqCst);
        if self.disk_full.load(Ordering::SeqCst) {
            return Err("no space left".into());
        }
        Ok(None)
    }

    fn report(&self, running: &ReleaseTag) -> Result<(), String> {
        assert_eq!(running.version(), VERSION);
        self.reported.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        _: &PublisherPolicy,
        _: &Attempt,
    ) -> Result<Release, Blocked> {
        if let Some(problem) = self.blocked.lock().unwrap().take() {
            return Err(Blocked::new(problem, "the system refused"));
        }
        if let Some(meanwhile) = &*self.unprepared.lock().unwrap() {
            meanwhile();
            return Err("the helper refused".into());
        }
        assert_eq!(request.cohort, Some(COHORT));
        assert_eq!(fs::read(stage.artifact_path()).unwrap(), BYTES);
        assert!(!self.store().legacy_marker_path().exists());
        let releases = self.releases.clone();
        let store = self.store();
        let refuse = self.refuse.load(Ordering::SeqCst);
        struct Cleanup(Option<Box<dyn FnOnce() + Send>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(cleanup) = self.0.take() {
                    cleanup();
                }
            }
        }
        let cleanup = Cleanup(self.cleanup.lock().unwrap().take());
        Ok(Box::new(move || {
            let _cleanup = cleanup;
            let marker = store.legacy_marker().unwrap();
            assert_eq!(marker.pending_version, stage.tag().version());
            assert_eq!(marker.startup_attempts, 0.0);
            if refuse {
                return Err("spawn refused".into());
            }
            releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
    }
}

fn ready(app: &mut Updates) {
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert_eq!(app.cohort(), Some(COHORT));
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert_eq!(
        app.state(),
        &State::Ready(ReleaseTag::parse_version("0.1.631-nightly.20261220.2").unwrap())
    );
}

fn preserved(app: &mut Updates, ticket: PreservationTicket) -> Job {
    let InstallStep::Recheck(job) = app.preservation_finished(ticket, Ok(())) else {
        panic!("expected recheck")
    };
    assert!(!app.accepts_mutations());
    job
}

fn viewer(probe: &Arc<Probe>, server: &Server, version: &str) -> Box<Updates> {
    let channel = Channel::Stable;
    let Launch::Run(app) = Updates::assemble(
        admit(Some("stable"), ReleaseTag::parse_version(version)),
        Settings {
            channel,
            ..probe.settings()
        },
        || {
            Updater::fixture(FixtureConfig {
                origin: server.origin.clone(),
                ca_der: server.ca.clone(),
                target: Target {
                    os: Os::Windows,
                    arch: Arch::X64,
                },
                policy: PublisherPolicy::WindowsUnenrolled,
                channel,
                native_only: false,
            })
        },
        || Ok(probe.clone()),
    ) else {
        panic!("unexpected yield")
    };
    app
}

#[test]
fn stable_ignores_a_personal_nightly_even_after_a_failed_start() {
    for stopped in [false, true] {
        let (probe, server) = (Probe::new(), Server::new());
        *probe.newer_copy.lock().unwrap() = Some("0.2.1-nightly.20261226.1");
        probe.copy_did_not_start.store(stopped, Ordering::SeqCst);
        server.set(
            "/landing/api/releases/latest",
            Response::ok(r#"{"release":{"tag":"v0.2.0"}}"#),
        );
        let mut app = viewer(&probe, &server, "0.2.0");
        let check = app.check().unwrap();
        assert_eq!(
            app.finish(check.run()),
            Event::UpToDate(Some(release("0.2.0")))
        );
        assert!(app.begin_install().is_none());
        assert!(app.accepts_mutations());
    }
}

#[test]
fn stable_never_substitutes_a_personal_nightly_for_an_offered_update() {
    let latest = "/landing/api/releases/latest";
    for before_download in [true, false] {
        let (probe, server) = (Probe::new(), Server::new());
        publish_as(
            &server,
            "0.2.1",
            "v0.2.1",
            latest,
            ["latest-win-x64.yml", "EVB-Viewer-0.2.1-x64-setup.exe"],
            &[],
        );
        let mut app = viewer(&probe, &server, "0.2.0");
        let check = app.check().unwrap();
        assert_eq!(app.finish(check.run()), Event::Available);
        let copy = Some("0.2.2-nightly.20261226.1");
        if before_download {
            *probe.newer_copy.lock().unwrap() = copy;
        }
        let download = app.download(|_| {}).unwrap();
        assert_eq!(app.finish(download.run()), Event::Ready);
        assert!(probe.dir.join(staged()).exists());
        *probe.newer_copy.lock().unwrap() = copy;
        // A withdrawn Stable must leave the app open, even if the copy appeared meanwhile.
        server.set(latest, none_eligible());
        let ticket = app.begin_install().unwrap();
        let job = preserved(&mut app, ticket);
        assert_eq!(app.finish(job.run()), Event::UpToDate(None));
        assert!(app.accepts_mutations());
        probe.uncharged();
    }
}

#[test]
fn native_nightly_installs_in_place_and_has_its_own_release_page() {
    let probe = Probe::new();
    let server = Server::new();
    server.set(
        "/landing/api/releases/latest",
        Response::ok(r#"{"release":{"tag":"v0.1.630"}}"#).header(
            "Set-Cookie",
            &format!("evb_release_cohort={COHORT}; Secure"),
        ),
    );
    publish_as(
        &server,
        VERSION,
        &format!("native-v{VERSION}"),
        "/landing/api/releases/native-nightly?platform=all",
        [
            "native-nightly-win-x64.yml",
            &format!("EVB-Viewer-{VERSION}-x64-setup.exe"),
        ],
        &[],
    );
    // The opted-in Stable should see the newest feed even with an intervening personal copy.
    let mut stable = viewer(&probe, &server, "0.1.629");
    *probe.newer_copy.lock().unwrap() = Some("0.1.630");
    stable.set_native_nightly(Some(true));
    let check = stable.check().unwrap();
    assert_eq!(stable.finish(check.run()), Event::Available);
    assert!(matches!(stable.state(), State::Available(offer, _) if offer.tag == release(VERSION)));
    drop(stable);
    *probe.newer_copy.lock().unwrap() = None;
    let mut app = viewer(&probe, &server, "0.1.631-nightly.20261220.1");
    ready(&mut app);
    assert_eq!(
        app.release_page(),
        Some(format!(
            "https://github.com/evb0110/evb-viewer/releases/tag/native-v{VERSION}"
        ))
    );
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn cancelling_slow_channel_check_drops_late_nightly_answer() {
    let (probe, server) = (Probe::new(), Server::new());
    let body = r#"{"release":{"tag":"v0.1.630"}}"#;
    let cookie = format!("evb_release_cohort={COHORT}; Secure");
    let resp = Response::ok(body).header("Set-Cookie", &cookie);
    server.set("/landing/api/releases/latest", resp);
    let exe = format!("EVB-Viewer-{VERSION}-x64-setup.exe");
    let tag = format!("native-v{VERSION}");
    let url = "/landing/api/releases/native-nightly?platform=all";
    let files = ["native-nightly-win-x64.yml", exe.as_str()];
    publish_as(&server, VERSION, &tag, url, files, &[]);
    let mut app = viewer(&probe, &server, "0.1.630");
    app.set_native_nightly(Some(true));
    let nightly = app.check().unwrap();
    assert!(app.cancel_check());
    app.set_native_nightly(Some(false));
    let stable = app.check().unwrap();
    assert_eq!(app.finish(nightly.run()), Event::Stale);
    assert!(matches!(app.state(), State::Checking));
    let expected = Event::UpToDate(Some(release("0.1.630")));
    assert_eq!(app.finish(stable.run()), expected);
    assert!(matches!(app.state(), State::Idle));
}

#[test]
fn checking_next_never_downloads_or_visits_an_electron_feed() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    assert!(app.download(|_| {}).is_none());
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Available);
    assert!(app.begin_install().is_none());
    assert!(
        !server
            .requests()
            .iter()
            .any(|(url, _)| url.contains("/latest"))
    );
    assert!(matches!(app.state(), State::Available(..)));
    assert!(
        !server
            .requests()
            .iter()
            .any(|(url, _)| url.ends_with(ARTIFACT))
    );
    assert!(!probe.dir.exists());
    let download = app.download(|_| {}).unwrap();
    assert!(app.download(|_| {}).is_none());
    assert!(app.cancel_check());
    assert_eq!(app.finish(download.run()), Event::Stale);
    assert!(!probe.dir.exists());
    probe.uncharged();
}

#[test]
fn retry_keeps_the_offer_but_rechecks_it_before_install() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let path = format!("/assets/{ARTIFACT}");
    server.set(&path, Response::status(503));
    let failed = app.download(|_| panic!("no bytes")).unwrap();
    assert!(matches!(
        app.finish(failed.run()),
        Event::Refused(Refusal::Unavailable(_))
    ));
    assert!(matches!(app.state(), State::Available(..)));
    assert!(app.begin_install().is_none());

    server.set(&path, Response::ok(BYTES));
    let (tx, rx) = std::sync::mpsc::channel();
    let retried = app.download(move |p| tx.send(p).unwrap()).unwrap();
    let completion = retried.run();
    let last = rx.into_iter().last().unwrap();
    assert!(app.advance(last));
    assert!(matches!(
        app.state(),
        State::Downloading { percent: 100, .. }
    ));
    assert!(app.begin_install().is_none());
    assert_eq!(app.finish(completion), Event::Ready);
    probe.uncharged();
}

#[test]
fn a_release_replaced_before_download_needs_another_click() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = offered(&probe, &server);
    publish(&server, NEWER);
    let download = app.download(|_| panic!("no replacement transfer")).unwrap();
    assert_eq!(app.finish(download.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(c, _) if c.tag == release(NEWER)));
    assert!(app.begin_install().is_none());
    assert!(!requested(&server, VERSION) && !requested(&server, NEWER));
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn a_release_replaced_during_its_transfer_is_discarded_not_followed() {
    let (probe, server) = (Probe::new(), Arc::new(feed()));
    let mut app = offered(&probe, &server);
    let publisher = server.clone();
    let mut published = false;
    let download = app
        .download(move |_| {
            if !std::mem::replace(&mut published, true) {
                publish(&publisher, NEWER);
            }
        })
        .unwrap();
    assert_eq!(app.finish(download.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(c, _) if c.tag == release(NEWER)));
    assert!(!probe.dir.join("stage.json").exists());
    assert!(!probe.dir.join(staged()).exists());
    assert!(requested(&server, VERSION));
    assert!(!requested(&server, NEWER));
}

#[test]
fn a_feed_that_keeps_moving_ends_in_an_offer_not_in_a_loop_or_failure() {
    let (probe, server) = (Probe::new(), Arc::new(feed()));
    let mut app = offered(&probe, &server);
    publish(&server, NEWER);
    let publisher = server.clone();
    let mut next = 4;
    let download = app
        .download(move |_| {
            publish(&publisher, &format!("0.1.631-nightly.20261220.{next}"));
            next += 1;
        })
        .unwrap();
    assert_eq!(app.finish(download.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(..)));
    let checks = server
        .requests()
        .iter()
        .filter(|(url, _)| url == LATEST)
        .count();
    assert!(checks < 12, "{checks} selections for one click");
    probe.uncharged();
}

#[test]
fn a_replacement_is_still_authenticated() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = offered(&probe, &server);
    publish(&server, NEWER);
    server.set(
        &format!("/assets/{}", installer(NEWER)),
        Response::ok(vec![0; BYTES.len()]),
    );
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Available);
    assert!(!requested(&server, NEWER));
    let download = app.download(|_| {}).unwrap();
    assert!(matches!(
        app.finish(download.run()),
        Event::Refused(Refusal::Integrity(_))
    ));
    assert!(!probe.dir.join(staged()).exists());
    probe.uncharged();
}

#[test]
fn a_replacement_that_failed_before_is_not_downloaded() {
    let (probe, server) = (Probe::new(), feed());
    let _commit = probe.store().commit_install(NEWER).unwrap();
    for _ in 0..3 {
        drop(probe.start(&server, "0.1.630"));
    }
    let mut app = offered(&probe, &server);
    publish(&server, NEWER);
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Suppressed);
    assert!(!requested(&server, NEWER));
}

#[test]
fn regular_check_keeps_verified_bytes_until_the_feed_changes_and_respects_skip() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    for offline in [false, true] {
        if offline {
            server.set(LATEST, Response::status(502));
        }
        let job = app.check().unwrap();
        assert_eq!(app.finish(job.run()), Event::Stale);
        assert_eq!(app.state(), &State::Ready(release(VERSION)));
    }
    publish(&server, NEWER);
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Available);
    let job = app.download(|_| {}).unwrap();
    assert!(app.download(|_| {}).is_none());
    assert_eq!(app.finish(job.run()), Event::Ready);
    assert_eq!(app.state(), &State::Ready(release(NEWER)));
    let job = app.check().unwrap();
    let result = job.run();
    app.dismiss_offer();
    assert_eq!(app.finish(result), Event::Stale);
    assert_eq!(app.state(), &State::Idle);
    probe.uncharged();
}

#[test]
fn a_release_replaced_before_restart_becomes_the_offer_and_nothing_is_installed() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    publish(&server, NEWER);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(offer, _) if offer.tag == release(NEWER)));
    assert!(app.accepts_mutations());
    probe.uncharged();
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert_eq!(app.state(), &State::Ready(release(NEWER)));
}

#[test]
fn a_release_replaced_while_the_helper_prepares_becomes_the_offer() {
    for replaced in [false, true] {
        let (probe, server) = (Probe::new(), Arc::new(feed()));
        let mut app = probe.start(&server, "0.1.630");
        ready(&mut app);
        let publisher = server.clone();
        *probe.unprepared.lock().unwrap() = Some(Box::new(move || {
            if replaced {
                publish(&publisher, NEWER);
            }
        }));
        let ticket = app.begin_install().unwrap();
        let job = preserved(&mut app, ticket);
        let expected = if replaced {
            Event::Available
        } else {
            Event::InstallFailed("the helper refused".into())
        };
        assert_eq!(app.finish(job.run()), expected);
        probe.uncharged();
    }
}

#[test]
fn a_release_replaced_after_the_app_quit_is_not_counted_as_a_failed_update() {
    let (probe, server) = (Probe::new(), feed());
    let _commit = probe.store().commit_install(VERSION).unwrap();
    *probe.previous.lock().unwrap() = Some(PreviousHandoff::Windows {
        outcome: "replaced".into(),
        problem: Some(Problem::Changed),
        relaunched: Some(true),
        raw: String::new(),
    });
    let mut app = probe.start(&server, "0.1.630");
    assert_eq!(app.startup_report().unwrap().legacy, None);
    probe.uncharged();
    ready(&mut app);
}

#[test]
fn a_refused_password_keeps_the_download_for_another_try() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    *probe.blocked.lock().unwrap() = Some(Problem::NotAuthorized);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(
        app.finish(job.run()),
        Event::InstallBlocked(Problem::NotAuthorized, "the system refused".into())
    );
    assert_eq!(app.state(), &State::Ready(release(VERSION)));
    assert!(app.accepts_mutations());
    probe.uncharged();

    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
}

#[test]
fn rights_lost_after_the_download_stop_the_install_before_the_quit() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "the policy changed");
    *probe.obstacle.lock().unwrap() = Some(obstacle);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(
        app.finish(job.run()),
        Event::InstallBlocked(Problem::NeedsAdministrator, "the policy changed".into())
    );
    assert_eq!(app.state(), &State::Ready(release(VERSION)));
    assert!(app.accepts_mutations());
    probe.uncharged();

    *probe.obstacle.lock().unwrap() = None;
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
}

#[test]
fn an_install_the_system_refused_after_the_app_quit_is_no_failed_version() {
    let (probe, server) = (Probe::new(), feed());
    let refused = Reply::Refused {
        problem: Problem::Busy,
        detail: "locked".into(),
    };
    for _ in 0..4 {
        let _commit = probe.store().commit_install(VERSION).unwrap();
        *probe.previous.lock().unwrap() = Some(PreviousHandoff::Linux(refused.clone()));
        let mut app = probe.start(&server, "0.1.630");
        let report = app.startup_report().unwrap();
        assert_eq!(report.legacy, None);
        assert_eq!(
            report.previous_handoff,
            Some(PreviousHandoff::Linux(refused.clone()))
        );
        ready(&mut app);
    }
    probe.uncharged();
}

#[test]
fn an_installation_that_cannot_take_the_update_offers_but_never_downloads() {
    let (probe, server) = (Probe::new(), feed());
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "Permission denied");
    *probe.obstacle.lock().unwrap() = Some(obstacle.clone());
    let mut app = offered(&probe, &server);
    assert_eq!(app.obstacle(), Some(&obstacle));
    assert!(app.download(|_| {}).is_none());
    assert!(matches!(app.state(), State::Available(..)));
    assert!(!requested(&server, VERSION) && !probe.dir.exists());
    app.dismiss_offer();
    assert_eq!(app.state(), &State::Idle);

    // An administrator can have changed that since.
    *probe.obstacle.lock().unwrap() = None;
    ready(&mut app);
}

/// Everything lands in the staging folder of the user's copy, and nothing in
/// the one of the app for all users.
#[test]
fn without_the_rights_the_update_can_go_into_a_copy_for_this_user() {
    let (probe, own, server) = (Probe::new(), Probe::new(), feed());
    *probe.for_me.lock().unwrap() = Some(own.clone());
    *probe.by_hand.lock().unwrap() = Some(Computer::at(&probe));
    *probe.obstacle.lock().unwrap() = Some(Blocked::new(Problem::Misplaced, "translocated"));
    let mut app = offered(&probe, &server);
    assert_eq!(app.way(), &Way::Itself, "the rights are not the cause");
    assert!(app.download_by(Way::ForMe, |_| {}).is_none());
    app.dismiss_offer();

    *probe.obstacle.lock().unwrap() = Some(Blocked::new(
        Problem::NeedsAdministrator,
        "Permission denied",
    ));
    // Where the user cannot keep updates at all, that copy is no way out.
    *own.obstacle.lock().unwrap() = Some(Blocked::new(Problem::UpdateFolder, "closed"));
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert_eq!(app.way(), &Way::Itself);
    app.dismiss_offer();
    *own.obstacle.lock().unwrap() = None;

    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert!(matches!(app.way(), Way::Offered { .. }));
    assert!(app.download(|_| {}).is_none());

    // An interrupted update of that copy is settled first.
    *own.previous.lock().unwrap() = Some(PreviousHandoff::Finalizing);
    let download = app.download_by(Way::ForMe, |_| {}).unwrap();
    assert!(matches!(
        app.finish(download.run()),
        Event::Refused(Refusal::Busy)
    ));
    assert!(!own.dir.exists());

    let check = app.check().unwrap();
    assert_eq!(app.way(), &Way::Itself);
    assert_eq!(app.finish(check.run()), Event::Available);
    let download = app.download_by(Way::ForMe, |_| {}).unwrap();
    assert_eq!(app.way(), &Way::ForMe);
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert!(own.dir.exists() && !probe.dir.exists());
}

#[test]
fn personal_copy_replaced_while_persisting_inferred_nightly_needs_fresh_consent() {
    let (probe, server) = (Probe::new(), Server::new());
    let mut app = viewer(&probe, &server, "0.1.631-nightly.20261220.1");
    *probe.newer_copy.lock().unwrap() = Some("0.2.1");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Ready);
    assert_eq!(app.state(), &State::Ready(release("0.2.1")));

    // The UI still shows the original Ready while saving the inferred choice.
    *probe.newer_copy.lock().unwrap() = Some("0.2.2");
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Ready);
    assert_eq!(app.state(), &State::Ready(release("0.2.2")));
    probe.uncharged();
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn a_newer_copy_of_this_user_is_opened_without_a_download() {
    let (probe, server) = (Probe::new(), feed());
    *probe.newer_copy.lock().unwrap() = Some(VERSION);
    let mut app = probe.start(&server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Ready);
    assert_eq!(app.way(), &Way::NewerCopy(false));
    assert_eq!(app.state(), &State::Ready(release(VERSION)));
    assert!(server.requests().is_empty());

    // Later the copy is gone, and the feed answers again.
    app.dismiss_offer();
    *probe.newer_copy.lock().unwrap() = None;
    ready(&mut app);
    assert_eq!(app.way(), &Way::Itself);
}

/// As after a power cut before the start, when the copy is a good one.
#[test]
fn a_copy_that_did_not_start_opens_again_when_asked_and_only_a_newer_release_replaces_it() {
    let (probe, server) = (Probe::new(), feed());
    *probe.newer_copy.lock().unwrap() = Some(VERSION);
    probe.copy_did_not_start.store(true, Ordering::SeqCst);
    let folder = probe.root.path().to_owned();
    let way = Way::CopyDidNotStart {
        folder,
        for_me: false,
    };
    let mut app = probe.start(&server, "0.1.630");
    // The feed has that same version, or does not answer.
    for answers in [true, false] {
        if !answers {
            server.set(LATEST, Response::status(502));
        }
        let check = app.check().unwrap();
        assert_eq!(app.finish(check.run()), Event::Ready);
        assert_eq!(app.way(), &way);
        assert_eq!(app.state(), &State::Ready(release(VERSION)));
        assert!(app.release_page().is_some());
        app.dismiss_offer();
    }
    publish(&server, NEWER);
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(offer, _) if offer.tag == release(NEWER)));

    publish(&server, VERSION);
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Ready);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

/// The user has no rights, and an administrator is at hand.
fn through_an_administrator(probe: &Arc<Probe>) -> Arc<Computer> {
    let computer = Computer::at(probe);
    *probe.for_me.lock().unwrap() = Some(Probe::new());
    *probe.by_hand.lock().unwrap() = Some(computer.clone());
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "Permission denied");
    *probe.obstacle.lock().unwrap() = Some(obstacle);
    computer
}

#[test]
fn an_administrator_gets_the_image_of_the_release_after_the_quit() {
    let (probe, server) = (Probe::new(), Server::new());
    publish_mac(&server, VERSION, false);
    let computer = through_an_administrator(&probe);
    let start = |version| probe.start_with(mac_updater(&server, Channel::Nightly), version);
    let mut app = start("0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert!(matches!(app.way(), Way::Offered { .. }));
    let download = app.download_by(Way::Administrator, |_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert_eq!(app.way(), &Way::Administrator);
    assert_eq!(requests_of(&server, ".dmg"), 1);
    assert_eq!(requests_of(&server, ".zip"), 0);
    assert!(!probe.dir.exists());

    // Nothing opens before the last work is kept.
    let ticket = app.begin_install().unwrap();
    let recheck = preserved(&mut app, ticket);
    assert_eq!(computer.starts.load(Ordering::SeqCst), 0);
    assert_eq!(app.finish(recheck.run()), Event::Exit);
    assert_eq!(computer.starts.load(Ordering::SeqCst), 1);
    probe.uncharged();

    // Nobody has installed it, so the old version offers it again without a
    // word about a failure.
    let mut app = start("0.1.630");
    let report = app.startup_report().unwrap();
    assert!(report.legacy.is_none() && report.previous_handoff.is_none());
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    drop(app);

    // Somebody has.
    *probe.obstacle.lock().unwrap() = None;
    let mut app = start(VERSION);
    let report = app.startup_report().unwrap();
    assert!(report.legacy.is_none() && report.previous_handoff.is_none());
    let check = app.check().unwrap();
    assert!(matches!(app.finish(check.run()), Event::UpToDate(_)));
}

/// The image would put the app into Applications, beside the one that runs.
#[test]
fn an_app_elsewhere_gets_the_update_only_for_this_user() {
    let (probe, server) = (Probe::new(), feed());
    through_an_administrator(&probe);
    *probe.by_hand.lock().unwrap() = None;
    let folder = PathBuf::from("/Applications/Utilities");
    *probe.folder.lock().unwrap() = Some(folder.clone());
    let mut app = offered(&probe, &server);
    let administrator = Administrator::InFolder(folder);
    assert_eq!(app.way(), &Way::Offered { administrator });
    assert!(app.download_by(Way::Administrator, |_| {}).is_none());
    assert!(matches!(app.state(), State::Available(_, Some(_))));
    let download = app.download_by(Way::ForMe, |_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
}

#[test]
fn an_image_that_did_not_open_is_told_and_offered_again() {
    let (probe, server) = (Probe::new(), Server::new());
    publish_mac(&server, VERSION, false);
    through_an_administrator(&probe);
    *probe.attempted.lock().unwrap() = None;
    let failed = PreviousHandoff::NotOpened(Problem::NotOpened, "the image: not mounted".into());
    *probe.previous.lock().unwrap() = Some(failed);
    let mut app = probe.start_with(mac_updater(&server, Channel::Nightly), "0.1.630");
    let report = app.startup_report().unwrap();
    let previous = report.previous_handoff.as_ref().unwrap();
    assert_eq!(previous.problem(), Some(Problem::NotOpened));
    *probe.previous.lock().unwrap() = None;
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let download = app.download_by(Way::Administrator, |_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
}

#[test]
fn a_release_without_an_image_or_a_connection_leaves_the_app_as_it_is() {
    let (probe, server) = (Probe::new(), Server::new());
    publish_mac(&server, VERSION, false);
    through_an_administrator(&probe);
    let mut app = probe.start_with(mac_updater(&server, Channel::Nightly), "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    // The connection is lost, and the offer stays.
    server.set(LATEST, Response::status(502));
    let download = app.download_by(Way::Administrator, |_| {}).unwrap();
    app.finish(download.run());
    assert!(matches!(app.state(), State::Available(..)));

    publish_mac(&server, VERSION, false);
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let archive = format!("EVB-Viewer-Next-{VERSION}-arm64.zip");
    let tag = format!("next-v{VERSION}");
    publish_as(
        &server,
        VERSION,
        &tag,
        LATEST,
        ["next-mac.yml", &archive],
        &[],
    );
    let download = app.download_by(Way::Administrator, |_| {}).unwrap();
    let event = app.finish(download.run());
    assert_ne!(event, Event::Ready);
    assert!(app.accepts_mutations());
    assert_eq!(requests_of(&server, ".dmg"), 0);
    probe.uncharged();
}

#[test]
fn a_skipped_newer_copy_of_this_user_does_not_end_the_updates() {
    let (probe, server) = (Probe::new(), feed());
    *probe.newer_copy.lock().unwrap() = Some(VERSION);
    let mut app = probe.start(&server, "0.1.630");
    app.set_skipped(Some(VERSION.to_owned()));
    publish(&server, NEWER);
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    assert!(matches!(app.state(), State::Available(offer, _) if offer.tag == release(NEWER)));
}

#[test]
fn no_network_at_restart_keeps_the_downloaded_update_ready() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    server.set(LATEST, Response::status(502));
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert!(matches!(
        app.finish(job.run()),
        Event::Refused(Refusal::Unavailable(_))
    ));
    assert_eq!(app.state(), &State::Ready(release(VERSION)));
    assert!(app.accepts_mutations());
    probe.uncharged();
    publish(&server, VERSION);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
}

#[test]
fn progress_from_a_cancelled_transfer_cannot_update_a_new_attempt() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let (tx, rx) = std::sync::mpsc::channel();
    let download = app.download(move |p| tx.send(p).unwrap()).unwrap();
    let completion = download.run();
    let late = rx.into_iter().last().unwrap();
    assert!(app.cancel_check());
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let new = app.download(|_| {}).unwrap();
    assert!(!app.advance(late));
    assert_eq!(app.finish(completion), Event::Stale);
    assert!(matches!(app.state(), State::Downloading { percent: 0, .. }));
    server.set(LATEST, none_eligible());
    assert_eq!(app.finish(new.run()), Event::UpToDate(None));
    assert_eq!(app.state(), &State::Idle);
    assert!(app.download(|_| {}).is_none());
    probe.uncharged();
}

#[test]
fn failed_checkpoint_cancel_late_callbacks_and_retry() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let failed = app.begin_install().unwrap();
    assert!(!app.accepts_mutations());
    assert!(matches!(
        app.preservation_finished(failed.clone(), Err("active note")),
        InstallStep::Held
    ));
    assert!(matches!(app.state(), State::Held { reason, .. } if *reason == "active note"));
    assert!(app.accepts_mutations());
    assert!(matches!(
        app.preservation_finished(failed, Ok(())),
        InstallStep::Stale
    ));
    probe.uncharged();
    let retry = app.begin_install().unwrap();
    assert!(matches!(
        app.preservation_finished(retry.clone(), Err("busy")),
        InstallStep::Held
    ));
    assert!(app.cancel_install());
    let fresh = app.begin_install().unwrap();
    assert!(matches!(
        app.preservation_finished(retry, Ok(())),
        InstallStep::Stale
    ));
    let job = preserved(&mut app, fresh);
    let (decision, worker) = waiting(job);
    probe.uncharged();
    app.authorize(decision);
    let completion = worker.join().unwrap();
    assert_eq!(app.finish(completion), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
    assert!(!app.cancel_install() && !app.accepts_mutations());
    drop(app);
    let candidate = probe.start(&server, "0.1.631-nightly.20261220.2");
    assert!(
        candidate
            .startup_report()
            .unwrap()
            .legacy
            .as_ref()
            .unwrap()
            .installation_applied
    );
    assert!(candidate.record_launch().unwrap().unwrap().legacy_cleared);
    candidate.record_session_inspected(2).unwrap().unwrap();
    candidate.record_clean_shutdown().unwrap().unwrap();
    drop(candidate);
    let later = probe.start(&server, "0.1.631-nightly.20261220.2");
    assert_eq!(
        later.record_launch().unwrap().unwrap().candidate,
        CandidateStatus::Tracked(CandidateHealth::Healthy)
    );
}

#[test]
fn cancelled_workers_and_late_ready_never_charge_or_release() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    let checked = app.check().unwrap().run();
    assert!(app.cancel_check());
    assert_eq!(app.finish(checked), Event::Stale);
    let checked = app.check().unwrap().run();
    assert_eq!(app.finish(checked), Event::Available);
    let staged = app.download(|_| {}).unwrap().run();
    assert!(app.cancel_check());
    assert_eq!(app.finish(staged), Event::Stale);
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    assert!(!app.accepts_mutations());
    let queued = preserved(&mut app, ticket);
    assert!(app.cancel_install());
    let before = server.requests().len();
    assert_eq!(app.finish(queued.run()), Event::Stale);
    assert_eq!(server.requests().len(), before);
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    assert!(app.cancel_install());
    assert!(app.stopping() && app.check().is_none());
    app.authorize(decision);
    let prepared = worker.join().unwrap();
    let new_check = app.check().unwrap();
    assert_eq!(app.finish(prepared), Event::Stale);
    assert_eq!(app.state(), &State::Checking);
    drop(new_check);
    assert!(app.cancel_check() && app.accepts_mutations());
    probe.uncharged();
}

#[test]
fn withdrawal_and_corruption_after_download_block_handoff() {
    for withdraw in [true, false] {
        let (probe, server) = (Probe::new(), feed());
        let mut app = probe.start(&server, "0.1.630");
        ready(&mut app);
        let ticket = app.begin_install().unwrap();
        if withdraw {
            server.set(LATEST, none_eligible());
        } else {
            fs::write(probe.dir.join(staged()), b"changed").unwrap();
        }
        let result = preserved(&mut app, ticket).run();
        let event = app.finish(result);
        if withdraw {
            assert_eq!(event, Event::UpToDate(None));
        } else {
            assert!(matches!(event, Event::Refused(Refusal::Integrity(_))));
        }
        assert!(app.accepts_mutations() && !probe.dir.join(staged()).exists());
        probe.uncharged();
    }
}

#[test]
fn marker_failure_and_spawn_refusal_keep_the_app_usable() {
    for spawn in [true, false] {
        let (probe, server) = (Probe::new(), feed());
        let mut app = probe.start(&server, "0.1.630");
        ready(&mut app);
        probe.refuse.store(spawn, Ordering::SeqCst);
        let ticket = app.begin_install().unwrap();
        let (decision, worker) = waiting(preserved(&mut app, ticket));
        if !spawn {
            fs::create_dir(probe.store().legacy_marker_path()).unwrap();
        }
        app.authorize(decision);
        let event = app.finish(worker.join().unwrap());
        assert!(
            matches!(event, Event::InstallFailed(_)),
            "spawn={spawn}: {event:?}"
        );
        assert!(app.accepts_mutations());
        if !spawn {
            fs::remove_dir(probe.store().legacy_marker_path()).unwrap();
        }
        probe.uncharged();
    }
}

#[test]
fn explicit_packaging_and_version_are_both_required_before_any_io() {
    let version = ReleaseTag::parse_version("0.1.630");
    for (pin, release, reason) in [
        (None, None, Disabled::DevelopmentIdentity),
        (None, version.clone(), Disabled::DevelopmentIdentity),
        (Some(""), version.clone(), Disabled::DevelopmentIdentity),
        (Some("store"), version.clone(), Disabled::Store),
        (
            Some("Direct"),
            version.clone(),
            Disabled::UnrecognizedPackaging,
        ),
        (Some("direct"), None, Disabled::NoReleaseVersion),
        (
            Some("direct"),
            ReleaseTag::parse_version("v0.1.630"),
            Disabled::NoReleaseVersion,
        ),
        (
            Some("direct"),
            ReleaseTag::parse_version("0.1"),
            Disabled::NoReleaseVersion,
        ),
    ] {
        let probe = Probe::new();
        let launch = Updates::assemble(
            admit(pin, release),
            probe.settings(),
            || panic!("selector constructed"),
            || panic!("platform constructed"),
        );
        let Launch::Run(mut app) = launch else {
            panic!("unexpected yield")
        };
        assert_eq!(app.state(), &State::Disabled(reason));
        assert!(app.check().is_none() && app.begin_install().is_none());
        assert!(app.accepts_mutations() && app.record_launch().is_none());
        assert_eq!(fs::read_dir(probe.root.path()).unwrap().count(), 0);
    }
    for pin in ["direct", "stable"] {
        assert_eq!(
            admit(Some(pin), version.clone()),
            Ok(version.clone().unwrap())
        );
    }
}

#[test]
fn runtime_environment_cannot_change_the_compiled_distribution_version_or_publisher() {
    let name = "runtime_environment_cannot_change_the_compiled_distribution_version_or_publisher";
    if std::env::var_os("EVB_ADMISSION_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .arg(name)
            .arg("--nocapture")
            .env("EVB_ADMISSION_CHILD", "yes")
            .env("EVB_APP_DISTRIBUTION", "direct")
            .env("EVB_APP_VERSION", "9.8.7")
            .env("EVB_WINDOWS_UPDATER_PUBLISHER", "Runtime override")
            .env("EVB_MACOS_DEVELOPER_TEAM_ID", "ZZZZZ99999")
            .env("EVB_REHEARSAL_ORIGIN", "https://127.0.0.1:1")
            .env("EVB_UPDATE_FEED_URL", "https://127.0.0.1:1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    assert_eq!(std::env::var("EVB_APP_VERSION").unwrap(), "9.8.7");
    let pin = option_env!("EVB_APP_VERSION").filter(|v| !v.is_empty());
    assert_eq!(
        crate::version::APP_VERSION,
        pin.unwrap_or(env!("CARGO_PKG_VERSION"))
    );
    let expected = admit(
        option_env!("EVB_APP_DISTRIBUTION"),
        pin.and_then(ReleaseTag::parse_version),
    );
    assert_eq!(compiled_admission(), expected);
    if let Err(reason) = expected {
        let probe = Probe::new();
        let Launch::Run(app) = Updates::start(probe.settings()) else {
            panic!("unexpected yield")
        };
        assert_eq!(app.state(), &State::Disabled(reason));
        assert_eq!(fs::read_dir(probe.root.path()).unwrap().count(), 0);
    }
    let windows = Target {
        os: Os::Windows,
        arch: Arch::X64,
    };
    if option_env!("EVB_WINDOWS_UPDATER_PUBLISHER").is_none() {
        assert_eq!(
            PublisherPolicy::for_this_build(windows),
            Ok(PublisherPolicy::WindowsUnenrolled)
        );
    }
    let mac = Target {
        os: Os::MacOs,
        arch: Arch::Arm64,
    };
    if option_env!("EVB_MACOS_DEVELOPER_TEAM_ID").is_none() {
        assert!(matches!(
            PublisherPolicy::for_this_build(mac),
            Err(Refusal::UnsupportedTrustPath(_))
        ));
    }
}

#[test]
fn old_version_yields_to_launcher_then_suppresses_three_failed_starts() {
    let (probe, server) = (Probe::new(), feed());
    fs::create_dir(&probe.dir).unwrap();
    let launcher = Arc::new(windows::Windows {
        dir: probe.dir.clone(),
        install: probe.root.path().join("install"),
        store: probe.store(),
        rights: |_| None,
        repair: |_| None,
        installation: |_| Installation::Whole,
        setup_runs: || false,
        by_hand: None,
        patience: Duration::ZERO,
        doubted: OnceLock::new(),
    });
    let start = || {
        Updates::assemble(
            ReleaseTag::parse_version("0.1.630").ok_or(Disabled::NoReleaseVersion),
            probe.settings(),
            || updater(&server),
            || Ok(launcher.clone()),
        )
    };
    let _commit = probe
        .store()
        .commit_install("0.1.631-nightly.20261220.2")
        .unwrap();
    let lock = File::create(probe.dir.join(LOCK_FILE)).unwrap();
    // A concurrent Unix spawn can hold another descriptor until exec.
    #[cfg(unix)]
    let _inherited = lock.try_clone().unwrap();
    let lock = StageLock::try_lock(lock).unwrap();
    assert!(matches!(start(), Launch::YieldToInstaller));
    assert_eq!(probe.store().legacy_marker().unwrap().startup_attempts, 0.0);
    drop(lock);
    fs::write(
        probe.dir.join(RESULT_FILE),
        br#"{"outcome":"deferred","relaunched":true}"#,
    )
    .unwrap();
    fs::write(probe.dir.join(staged()), BYTES).unwrap();
    for count in 1..=3 {
        let Launch::Run(mut app) = start() else {
            panic!("unexpected yield")
        };
        let report = app.startup_report().unwrap();
        assert_eq!(
            report.previous_handoff,
            (count == 1).then(|| PreviousHandoff::Windows {
                outcome: "deferred".into(),
                problem: Some(Problem::Other),
                relaunched: Some(true),
                raw: r#"{"outcome":"deferred","relaunched":true}"#.into(),
            })
        );
        assert_eq!(
            report.legacy.as_ref().unwrap().marker.startup_attempts,
            f64::from(count)
        );
        if count == 3 {
            let job = app.check().unwrap();
            assert_eq!(app.finish(job.run()), Event::Suppressed);
            assert!(app.begin_install().is_none() && !probe.dir.join(staged()).exists());
        }
    }
}

#[test]
fn windows_manifest_matches_launcher_and_cancel_removes_preparation() {
    let (probe, server) = (Probe::new(), feed());
    let install = probe.root.path().join("install");
    fs::create_dir(&install).unwrap();
    fs::write(install.join(LAUNCHER_EXECUTABLE), BYTES).unwrap();
    let launcher = Arc::new(windows::Windows {
        dir: probe.dir.clone(),
        install: install.clone(),
        store: probe.store(),
        rights: |_| None,
        repair: |_| None,
        installation: |_| Installation::Whole,
        setup_runs: || false,
        by_hand: None,
        patience: Duration::ZERO,
        doubted: OnceLock::new(),
    });
    let launch = Updates::assemble(
        admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
        probe.settings(),
        || updater(&server),
        || Ok(launcher),
    );
    let Launch::Run(mut app) = launch else {
        panic!("unexpected yield")
    };
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    assert!(!probe.dir.join(HANDOFF_FILE).exists());
    let path = probe.dir.join(HANDOFF_FILE).with_extension("partial");
    let bytes = fs::read(&path).unwrap();
    assert!(
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .unwrap()
            .get("native_nightly")
            .is_none()
    );
    let manifest: Handoff = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(manifest.schema, evb_updater::windows::HANDOFF_SCHEMA);
    assert_eq!(manifest.install_dir, install);
    assert_eq!(manifest.version, VERSION);
    assert_eq!(manifest.app_pid, std::process::id());
    assert_eq!(manifest.channel, HandoffChannel::Nightly);
    assert_eq!(manifest.cohort.as_deref(), Some(COHORT));
    assert!(app.cancel_install());
    app.authorize(decision);
    assert_eq!(app.finish(worker.join().unwrap()), Event::Stale);
    assert!(!path.exists() && !probe.dir.join(LAUNCHER_EXECUTABLE).exists());
    assert!(
        !probe
            .settings()
            .profile_dir
            .join(LEGACY_MARKER_FILE)
            .exists()
    );
}

/// The app calls `confirm_start` at its first drawn page or Start page.
#[test]
fn an_update_is_confirmed_only_when_asked_even_if_updates_are_unavailable() {
    let probe = Probe::new();
    for (previous, wanted) in [(None, 0), (Some(PreviousHandoff::Finalizing), 1)] {
        *probe.previous.lock().unwrap() = previous;
        let launch = Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version(VERSION)),
            probe.settings(),
            || Err(Refusal::UnsupportedTarget("unsupported")),
            || Ok(probe.clone()),
        );
        let Launch::Run(mut app) = launch else {
            panic!("unexpected yield")
        };
        assert!(matches!(app.state(), State::Disabled(_)));
        assert_eq!(probe.confirmed.load(Ordering::SeqCst), 0);
        if let Some(confirm) = app.confirm_start() {
            confirm().unwrap();
        }
        assert_eq!(probe.confirmed.load(Ordering::SeqCst), wanted);
    }
}

/// What the app does when it quits before a usable page, such as minimised.
#[test]
fn normal_quits_without_a_page_are_no_failed_starts() {
    let (probe, server) = (Probe::new(), feed());
    let _commit = probe.store().commit_install(VERSION).unwrap();
    for start in 0..5 {
        *probe.previous.lock().unwrap() = Some(PreviousHandoff::Finalizing);
        let app = probe.start(&server, VERSION);
        assert!(
            !matches!(
                app.startup_report().unwrap().candidate,
                CandidateStatus::Tracked(CandidateHealth::Failing { .. })
            ),
            "{start}"
        );
        app.report_start().unwrap();
        assert_eq!(probe.reported.load(Ordering::SeqCst), start + 1);
        app.record_launch().unwrap().unwrap();
        app.record_clean_shutdown().unwrap().unwrap();
    }
}

#[test]
fn a_failed_confirmation_is_tried_again_without_a_restart() {
    let (probe, server) = (Probe::new(), feed());
    *probe.previous.lock().unwrap() = Some(PreviousHandoff::Finalizing);
    probe.disk_full.store(true, Ordering::SeqCst);
    let mut app = probe.start(&server, VERSION);
    let confirm = app.confirm_start().unwrap();
    assert!(confirm().is_err());
    let job = app.check().unwrap();
    assert!(matches!(
        app.finish(job.run()),
        Event::Refused(Refusal::Storage(_))
    ));
    assert!(server.requests().is_empty());

    probe.disk_full.store(false, Ordering::SeqCst);
    assert_eq!(confirm(), Ok(None));
    let job = app.check().unwrap();
    assert!(matches!(app.finish(job.run()), Event::UpToDate(_)));
    assert_eq!(probe.confirmed.load(Ordering::SeqCst), 4);
}

#[test]
fn an_unreadable_handoff_at_startup_recovers_without_a_restart() {
    let (probe, server) = (Probe::new(), feed());
    let unsettled = || Some(PreviousHandoff::Unsettled("cannot be read".into()));
    *probe.previous.lock().unwrap() = unsettled();
    let mut app = probe.start(&server, VERSION);
    assert_eq!(app.state(), &State::Idle);
    assert_eq!(app.startup_report().unwrap().previous_handoff, unsettled());

    *probe.previous.lock().unwrap() = unsettled();
    let job = app.check().unwrap();
    assert_eq!(
        app.finish(job.run()),
        Event::Refused(Refusal::Storage("cannot be read".into()))
    );
    assert!(server.requests().is_empty());

    let confirm = app.confirm_start().unwrap();
    assert_eq!(confirm(), Ok(None));
    let job = app.check().unwrap();
    assert!(matches!(app.finish(job.run()), Event::UpToDate(_)));
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_handoff_that_cannot_be_read_stays_open_until_it_can() {
    use evb_updater::macos::{JOURNAL_FILE, MacVerifier};
    let probe = Probe::new();
    fs::create_dir(&probe.dir).unwrap();
    let mac = macos::Mac {
        dir: probe.dir.clone(),
        own_copy: None,
        verifier: MacVerifier::new(probe.root.path().join("unused")),
        settled: Mutex::default(),
    };
    let running = ReleaseTag::parse_version(VERSION).unwrap();
    let journal = probe.dir.join(JOURNAL_FILE);
    fs::write(&journal, b"{").unwrap();
    assert!(matches!(
        mac.recover(&running),
        Ok(Some(PreviousHandoff::Unsettled(_)))
    ));
    assert!(mac.confirm(&running).is_err());
    assert!(!*mac.settled.lock().unwrap());
    fs::remove_file(journal).unwrap();
    assert_eq!(mac.confirm(&running), Ok(None));
    assert!(*mac.settled.lock().unwrap());
}

/// The app for all users opened this copy and waits for the word that it is usable.
#[cfg(target_os = "macos")]
#[test]
fn the_own_copy_says_that_it_is_usable_and_not_before() {
    use evb_updater::macos::MacVerifier;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let running = ReleaseTag::parse_version(VERSION).unwrap();
    for (quits, readable) in [(false, true), (true, true), (false, false), (true, false)] {
        let probe = Probe::new();
        fs::create_dir(&probe.dir).unwrap();
        let bundle = probe.root.path().join("Viewer.app");
        fs::create_dir(&bundle).unwrap();
        let mac = macos::Mac {
            dir: probe.dir.clone(),
            own_copy: None,
            verifier: MacVerifier::new(bundle.clone()),
            settled: Mutex::default(),
        };
        let folder = bundle.metadata().unwrap();
        let folder = serde_json::json!({
            "inode": folder.ino(),
            "created": folder.created().unwrap(),
        });
        let mark = probe.dir.join("not-started");
        fs::write(&mark, folder.to_string()).unwrap();
        let access = |mode| fs::set_permissions(&mark, fs::Permissions::from_mode(mode)).unwrap();
        if !readable {
            access(0o000);
        }
        let recovered = mac.recover(&running);
        assert_eq!(recovered, Ok(Some(PreviousHandoff::Finalizing)));
        assert!(mark.exists());
        // It is not known who has to say it, so that is asked again.
        if !readable {
            assert!(mac.confirm(&running).is_err());
            assert!(mac.report(&running).is_err());
            assert!(mark.exists());
            access(0o600);
        }
        if quits {
            mac.report(&running).unwrap();
        } else {
            assert_eq!(mac.confirm(&running), Ok(None));
        }
        assert!(!mark.exists());
    }
}

#[test]
fn unsupported_selector_keeps_candidate_health_without_offer() {
    let probe = Probe::new();
    let _commit = probe
        .store()
        .commit_install("0.1.631-nightly.20261220.2")
        .unwrap();
    let launch = Updates::assemble(
        admit(
            Some("direct"),
            ReleaseTag::parse_version("0.1.631-nightly.20261220.2"),
        ),
        probe.settings(),
        || Err(Refusal::UnsupportedTarget("unsupported")),
        || Ok(probe.clone()),
    );
    let Launch::Run(mut app) = launch else {
        panic!("unexpected yield")
    };
    assert!(matches!(
        app.state(),
        State::Disabled(Disabled::Unsupported(_))
    ));
    assert!(app.check().is_none() && app.accepts_mutations());
    assert!(app.record_launch().unwrap().unwrap().legacy_cleared);
}

#[cfg(target_os = "macos")]
#[test]
fn candidate_acknowledges_only_once_usable_and_can_check_after_helper_finalizes() {
    use evb_updater::macos::{ACK_FILE, JOURNAL_FILE, LOCK_FILE, MacVerifier, Outcome};
    use std::time::{Duration, Instant};
    let (probe, server) = (Probe::new(), feed());
    // An empty directory for canonical path comparison, no executable or bundle contents.
    let root = probe.root.path().canonicalize().unwrap();
    let target = root.join("empty.app");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&probe.dir).unwrap();
    let dir = probe.dir.canonicalize().unwrap();
    let mac = Arc::new(macos::Mac {
        dir: dir.clone(),
        own_copy: None,
        verifier: MacVerifier::new(target.clone()),
        settled: Mutex::default(),
    });
    let _commit = probe
        .store()
        .commit_install("0.1.631-nightly.20261220.2")
        .unwrap();
    let lock = File::create(dir.join(LOCK_FILE)).unwrap();
    let lock = StageLock::try_lock(lock).unwrap();
    let mut journal = serde_json::json!({
        "schema":1, "target":target, "staged":dir.join("swap.app"),
        "old_version":"0.1.630","new_version":"0.1.631-nightly.20261220.2","phase":"launched"
    });
    fs::write(dir.join(JOURNAL_FILE), journal.to_string()).unwrap();
    fs::write(dir.join(staged()), BYTES).unwrap();
    let launch = Updates::assemble(
        admit(
            Some("direct"),
            ReleaseTag::parse_version("0.1.631-nightly.20261220.2"),
        ),
        probe.settings(),
        || updater(&server),
        || Ok(mac),
    );
    let Launch::Run(mut app) = launch else {
        panic!("the candidate must run")
    };
    assert_eq!(
        app.startup_report().unwrap().previous_handoff,
        Some(PreviousHandoff::Finalizing)
    );
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Refused(Refusal::Busy));
    assert!(!dir.join(ACK_FILE).exists(), "no page was drawn yet");
    let confirm = app.confirm_start().unwrap();
    // The receipt cannot be written now, but a little later it can.
    let obstacle = dir.join(ACK_FILE).with_extension("json.tmp");
    fs::create_dir(&obstacle).unwrap();
    assert!(confirm().is_err());
    assert!(!dir.join(ACK_FILE).exists());
    fs::remove_dir(obstacle).unwrap();
    let helper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(6);
        while !dir.join(ACK_FILE).is_file() {
            assert!(Instant::now() < deadline, "missing launch acknowledgement");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(dir.join(staged()).exists());
        journal["phase"] = "installed".into();
        fs::write(dir.join(JOURNAL_FILE), journal.to_string()).unwrap();
        drop(lock);
    });
    let confirmed = confirm().unwrap();
    helper.join().unwrap();
    assert!(matches!(
        confirmed,
        Some(PreviousHandoff::Mac(Outcome::Installed { .. }))
    ));
    assert_eq!(confirm(), Ok(None));
    assert!(!probe.dir.join(staged()).exists());
    let job = app.check().unwrap();
    assert!(matches!(app.finish(job.run()), Event::UpToDate(_)));
}

#[cfg(target_os = "macos")]
#[test]
fn unresolved_mac_lock_keeps_stage_and_defers_checks_only_until_finalization() {
    use evb_updater::macos::{LOCK_FILE, MacVerifier};
    let (probe, server) = (Probe::new(), feed());
    fs::create_dir(&probe.dir).unwrap();
    let mac = Arc::new(macos::Mac {
        dir: probe.dir.clone(),
        own_copy: None,
        verifier: MacVerifier::new(probe.root.path().join("unused")),
        settled: Mutex::default(),
    });
    let _commit = probe
        .store()
        .commit_install("0.1.631-nightly.20261220.2")
        .unwrap();
    let lock = File::create(probe.dir.join(LOCK_FILE)).unwrap();
    let lock = StageLock::try_lock(lock).unwrap();
    fs::write(probe.dir.join(staged()), BYTES).unwrap();
    let launch = Updates::assemble(
        admit(
            Some("direct"),
            ReleaseTag::parse_version("0.1.631-nightly.20261220.2"),
        ),
        probe.settings(),
        || updater(&server),
        || Ok(mac),
    );
    let Launch::Run(mut app) = launch else {
        panic!("the candidate must run")
    };
    assert_eq!(
        app.startup_report().unwrap().previous_handoff,
        Some(PreviousHandoff::Finalizing)
    );
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Refused(Refusal::Busy));
    assert!(server.requests().is_empty());
    assert_eq!(fs::read(probe.dir.join(staged())).unwrap(), BYTES);
    drop(lock);
    let job = app.check().unwrap();
    assert!(matches!(app.finish(job.run()), Event::UpToDate(_)));
}

#[test]
fn dismiss_offer_clears_ready_state_after_download() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630-nightly.20261219.1");
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Available);
    let download = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert!(matches!(app.state(), State::Ready(_)));

    // C9 (§7 Second review): Defer and Skip dismiss the offer after Download too.
    app.dismiss_offer();
    assert_eq!(app.state(), &State::Idle);
    assert!(app.check().is_some());
}

#[test]
fn cancelling_a_stalled_download_does_not_offer_a_retry_against_the_held_lock() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let (blocked, waiting) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let download = app
        .download(move |_| {
            blocked.send(()).unwrap();
            let _ = gate.recv();
        })
        .unwrap();
    let worker = std::thread::spawn(move || download.run());
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(lock_held(&probe.dir.join(".lock")));
    assert!(app.cancel_check());
    let stopping = app.stopping();
    let offered_check_while_locked = app.check().is_some();
    release.send(()).unwrap();
    let completion = worker.join().unwrap();
    assert!(
        stopping,
        "cancelling does not release the worker's staging lock"
    );
    assert!(
        !offered_check_while_locked,
        "the old download still owns the staging lock"
    );
    assert!(!lock_held(&probe.dir.join(".lock")));
    assert!(!app.stopping());
    let check = app
        .check()
        .expect("the worker released the lock, before its stale reply");
    assert_eq!(app.finish(completion), Event::Stale);
    assert_eq!(app.finish(check.run()), Event::Available);
    let retry = app.download(|_| {}).unwrap();
    assert_eq!(app.finish(retry.run()), Event::Ready);
    probe.uncharged();
}

/// Runs `job` until the server holds its answer back, cancels, and returns the
/// completion once the worker ends. Far below every network timeout.
fn cancel_stalled(
    app: &mut Updates,
    server: &Server,
    path: &str,
    job: Job,
    cancel: fn(&mut Updates) -> bool,
) -> Completion {
    let reached = |server: &Server| {
        let requests = server.requests();
        requests.iter().filter(|(url, _)| url == path).count()
    };
    let before = reached(server);
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(job.run()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while reached(server) == before {
        assert!(std::time::Instant::now() < deadline, "no request");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(cancel(app));
    ended
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("cancelling must end a job whose server stopped sending")
}

#[test]
fn cancelling_ends_a_download_whose_server_stopped_sending() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = offered(&probe, &server);
    let path = format!("/assets/{ARTIFACT}");
    server.set(&path, Response::ok(BYTES).stalled());
    let job = app.download(|_| {}).unwrap();
    let completion = cancel_stalled(&mut app, &server, &path, job, Updates::cancel_check);
    assert!(!app.stopping() && !lock_held(&probe.dir.join(".lock")));
    assert_eq!(app.finish(completion), Event::Stale);

    server.set(&path, Response::ok(BYTES));
    ready(&mut app);
    probe.uncharged();
}

#[test]
fn cancelling_a_restart_ends_its_stalled_recheck_and_keeps_the_download() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    server.set(LATEST, Response::ok("{").stalled());
    let completion = cancel_stalled(&mut app, &server, LATEST, job, Updates::cancel_install);
    assert!(!app.stopping() && !lock_held(&probe.dir.join(".lock")));
    assert_eq!(app.finish(completion), Event::Stale);
    assert_eq!(
        fs::read(probe.dir.join(staged())).unwrap(),
        BYTES,
        "a cancelled restart must not discard the update"
    );

    // Starting the restart again reuses the download and installs once.
    publish(&server, VERSION);
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert_eq!(app.finish(job.run()), Event::Exit);
    assert_eq!(probe.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn a_recheck_that_still_runs_after_cancel_admits_no_check() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    assert!(app.cancel_install());
    assert!(app.stopping() && app.check().is_none());
    assert_eq!(app.finish(job.run()), Event::Stale);
    assert!(!app.stopping() && app.check().is_some());
}

#[test]
fn an_outdated_marker_is_removed_unless_a_handoff_holds_a_lock() {
    let (probe, server) = (Probe::new(), feed());
    fs::create_dir_all(&probe.dir).unwrap();
    let start = |running| {
        let app = probe.start(&server, running);
        let report = app.startup_report().unwrap();
        (report.legacy.is_some(), report.outdated_marker.is_some())
    };
    let _commit = probe.store().commit_install(VERSION).unwrap();
    for name in [".lock", LOCK_FILE] {
        let lock = File::create(probe.dir.join(name)).unwrap();
        let _held = StageLock::try_lock(lock).unwrap();
        // Not removed yet, but neither counted nor reported.
        assert_eq!(start(NEWER), (false, false), "{name}");
        let marker = probe.store().legacy_marker().unwrap();
        assert_eq!(marker.startup_attempts, 0.0);
    }
    assert_eq!(start(NEWER), (false, true));
    assert!(!probe.store().legacy_marker_path().exists());
    assert_eq!(start(NEWER), (false, false));
}

#[test]
fn a_marker_that_is_not_older_stays() {
    let (probe, server) = (Probe::new(), feed());
    for (pending, running) in [
        (NEWER, VERSION),
        ("v0.1.637+build", "0.1.637-nightly.20261223.2"),
        ("0.1.637", "0.1.637"),
        ("unreadable", "0.1.637"),
    ] {
        let _commit = probe.store().commit_install(pending).unwrap();
        let app = probe.start(&server, running);
        assert!(app.startup_report().unwrap().legacy.is_some(), "{pending}");
        assert!(probe.store().legacy_marker_path().exists(), "{pending}");
    }
}

#[test]
fn cancel_check_aborts_in_flight_download_and_removes_partial() {
    let payload = vec![0x3c_u8; 2 * 1024 * 1024];
    let server = Server::new();
    server.set(
        LATEST,
        Response::ok(r#"{"release":{"tag":"next-v0.1.631-nightly.20261220.2"}}"#).header(
            "Set-Cookie",
            &format!("evb_release_cohort={COHORT}; Secure"),
        ),
    );
    let digest = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&payload));
    let metadata = format!(
        "version: 0.1.631-nightly.20261220.2\nfiles:\n  - url: {ARTIFACT}\n    sha512: {digest}\n    size: {}\npath: {ARTIFACT}\nsha512: {digest}\n",
        payload.len()
    );
    let asset = |name: &str, bytes: &[u8]| {
        let path = format!(
            "/gh/evb0110/evb-viewer/releases/download/next-v0.1.631-nightly.20261220.2/{name}"
        );
        let target = format!("/assets/{name}");
        server.redirect(&path, 302, &target);
        server.set(&target, Response::ok(bytes));
        serde_json::json!({
            "name": name, "size": bytes.len(), "state": "uploaded",
            "digest": format!("sha256:{}", Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>()),
            "browser_download_url": format!("{}{path}", server.origin),
        })
    };
    let record = serde_json::json!({
        "tag_name": "next-v0.1.631-nightly.20261220.2", "draft": false, "prerelease": true,
        "assets": [asset("next-win-x64.yml", metadata.as_bytes()), asset(ARTIFACT, &payload)],
    });
    server.set(
        "/api/repos/evb0110/evb-viewer/releases/tags/next-v0.1.631-nightly.20261220.2",
        Response::ok(record.to_string()),
    );

    let probe = Probe::new();
    let mut app = probe.start(&server, "0.1.630");
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
    let max_percent = Arc::new(AtomicUsize::new(0));
    let max_percent_worker = max_percent.clone();
    let mut signaled = false;

    let download = app
        .download(move |progress| {
            max_percent_worker.fetch_max(usize::from(progress.percent), Ordering::SeqCst);
            if !signaled {
                signaled = true;
                let _ = started_tx.send(());
                let _ = cancelled_rx.recv();
            }
        })
        .unwrap();

    let worker = std::thread::spawn(move || download.run());
    started_rx.recv().unwrap();
    assert!(app.cancel_check());
    assert_eq!(app.state(), &State::Idle);
    cancelled_tx.send(()).unwrap();

    let completion = worker.join().unwrap();
    assert!(matches!(completion.result, Ok(Done::Cancelled)));
    assert_eq!(app.finish(completion), Event::Stale);
    assert!(
        max_percent.load(Ordering::SeqCst) < 100,
        "cancelled download must abort before reading 100% of bytes"
    );
    let left = fs::read_dir(&probe.dir).unwrap();
    let left: Vec<_> = left.map(|it| it.unwrap().file_name()).collect();
    assert!(
        !left.iter().any(|it| it.to_string_lossy().contains("setup")),
        "a cancelled download must leave nothing: {left:?}"
    );
    probe.uncharged();
}

#[test]
fn the_first_start_after_electron_reports_the_update_and_offers_nothing() {
    let (probe, server) = (Probe::new(), feed());
    // Electron's own marker, written just before it started the installer.
    let marker = |pending: &str, attempts: u32| {
        fs::write(
            probe.store().legacy_marker_path(),
            serde_json::json!({
                "version":1, "pendingVersion":pending, "installRequestedAt":1, "startupAttempts":attempts
            })
            .to_string(),
        )
        .unwrap();
    };
    marker(VERSION, 0);
    let mut app = probe.start(&server, VERSION);
    let legacy = app.startup_report().unwrap().legacy.as_ref().unwrap();
    assert!(legacy.installation_applied);
    let check = app.check().unwrap();
    assert!(matches!(app.finish(check.run()), Event::UpToDate(_)));
    assert!(app.record_launch().unwrap().unwrap().legacy_cleared);
    drop(app);
    // An older attempt that failed for good says nothing about this version.
    marker("0.1.630", 3);
    let app = probe.start(&server, VERSION);
    assert_eq!(app.startup_report().unwrap().legacy, None);
    assert!(!probe.store().legacy_marker_path().exists());
}

#[test]
fn only_the_files_of_the_electron_updater_are_removed() {
    let root = tempfile::tempdir().unwrap();
    let (caches, profile) = (root.path().join("caches"), root.path().join("profile"));
    let electron = caches.join("evb-viewer-updater");
    let shipit = caches.join("com.evb.viewer.ShipIt");
    let native = caches.join("evb-viewer-native-updater");
    for dir in [&electron.join("pending"), &shipit, &native, &profile] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("file"), BYTES).unwrap();
    }
    fs::write(profile.join(".updaterId"), "id").unwrap();
    // A setup that was cut runs from there again.
    remove_electron_updater(&caches, &profile, false, true, || Ok(false));
    assert!(electron.join("pending").join("file").exists());
    remove_electron_updater(&caches, &profile, false, false, || Ok(false));
    assert!(!electron.exists() && !profile.join(".updaterId").exists());
    assert!(shipit.exists());
    remove_electron_updater(&caches, &profile, true, false, || Ok(false));
    assert!(!shipit.exists());
    assert!(native.join("file").exists() && profile.join("file").exists());
}

#[test]
fn shipit_caches_stay_until_shipit_is_proved_idle() {
    let root = tempfile::tempdir().unwrap();
    let (caches, profile) = (root.path().join("caches"), root.path().join("profile"));
    let electron = caches.join("evb-viewer-updater");
    let shipit = caches.join("com.evb.viewer.ShipIt");
    for dir in [&electron, &shipit, &profile] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("file"), BYTES).unwrap();
    }

    // Active ShipIt or an unreadable process list keeps both legacy caches,
    // even after startup has settled.
    remove_electron_updater(&caches, &profile, true, false, || Ok(true));
    assert!(electron.join("file").exists());
    assert!(shipit.join("file").exists());

    remove_electron_updater(&caches, &profile, true, false, || {
        Err(std::io::Error::other("ps failed"))
    });
    assert!(electron.join("file").exists());
    assert!(shipit.join("file").exists());

    // Once ShipIt is proved idle, both legacy caches go.
    remove_electron_updater(&caches, &profile, true, false, || Ok(false));
    assert!(!electron.exists());
    assert!(!shipit.exists());

    // With both caches already gone, the ShipIt check is not run.
    let mut asked = false;
    remove_electron_updater(&caches, &profile, true, false, || {
        asked = true;
        Ok(false)
    });
    assert!(!asked);
}

/// The first EVB Viewer that is the native app.
const SUCCESSOR: &str = "0.2.0";

fn publish_evb_viewer(server: &Server, native: bool) {
    let artifact = format!("EVB-Viewer-{SUCCESSOR}-x64-setup.exe");
    let marker: &[&str] = if native {
        &["evb-viewer-native.json"]
    } else {
        &[]
    };
    publish_as(
        server,
        SUCCESSOR,
        &format!("v{SUCCESSOR}"),
        "/landing/api/releases/latest",
        ["latest-win-x64.yml", &artifact],
        marker,
    );
}

/// What an EVB Viewer does after the system has started it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Start {
    #[default]
    Works,
    /// The system does not start it at all.
    Refused,
    /// It ends, or hangs, before it has claimed its profile.
    Silent,
    /// It ends just after that.
    Dies,
}

/// A computer on which EVB Viewer can be installed, run and started.
#[derive(Default)]
struct Computer {
    /// The same computer for an administrator, and for this user alone.
    others: Mutex<Option<[Arc<Computer>; 2]>>,
    root: PathBuf,
    /// EVB Viewer's profile.
    profile: PathBuf,
    installed: Mutex<Option<(ReleaseTag, Start)>>,
    /// How an app starts that the setup installed.
    setup: Mutex<Start>,
    claim: Mutex<Option<StageLock>>,
    running: AtomicBool,
    broken_setup: AtomicBool,
    obstacle: Mutex<Option<Blocked>>,
    starts: AtomicUsize,
    /// Called when the setup begins to change the computer.
    setting_up: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Called just before that.
    preparing: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// An earlier move was cut and is not over, or cannot be settled.
    unsettled: Mutex<Option<Result<(), String>>>,
    kept: Mutex<Option<PathBuf>>,
    itself: Weak<Computer>,
}

impl Computer {
    fn at(probe: &Probe) -> Arc<Self> {
        Arc::new_cyclic(|itself| Self {
            itself: itself.clone(),
            root: probe.root.path().join("successor"),
            profile: probe.root.path().join("EVB Viewer"),
            ..Self::default()
        })
    }

    fn put(&self, version: &str, start: Start) {
        let version = ReleaseTag::parse_version(version).unwrap();
        *self.installed.lock().unwrap() = Some((version, start));
    }

    /// The start of an instance, as `application::Instance::claim` does it.
    fn claim(&self) {
        fs::create_dir_all(&self.profile).unwrap();
        let lock = File::create(self.profile.join("native-instance.lock")).unwrap();
        *self.claim.lock().unwrap() = Some(StageLock::try_lock(lock).unwrap());
        let id = format!("start {}", self.starts.load(Ordering::SeqCst));
        fs::write(self.profile.join("native-instance"), id).unwrap();
    }
}

impl PublisherVerifier for Computer {
    fn verify(&self, _: &Path, _: &Path, _: &PublisherPolicy) -> Result<String, String> {
        Ok(TEAM.into())
    }
}

impl Place for Computer {
    fn staging(&self) -> &Path {
        &self.root
    }
    fn native(&self) -> Option<Native> {
        let installed = self.installed.lock().unwrap();
        installed.as_ref().map(|(version, _)| Native {
            app: "EVB Viewer".into(),
            version: Some(version.clone()),
        })
    }
    fn occupied(&self) -> Result<bool, String> {
        Ok(self.running.load(Ordering::SeqCst))
    }
    fn obstacle(&self) -> Option<Blocked> {
        self.obstacle.lock().unwrap().clone()
    }
    fn with_administrator(&self) -> Option<Arc<dyn Place>> {
        Some(self.others.lock().unwrap().as_ref()?[0].clone())
    }
    fn for_this_user(&self) -> Option<Arc<dyn Place>> {
        Some(self.others.lock().unwrap().as_ref()?[1].clone())
    }
    fn recover(&self) -> Result<bool, String> {
        match self.unsettled.lock().unwrap().clone() {
            Some(left) => left.map(|()| false),
            None => Ok(true),
        }
    }
    fn kept(&self) -> Result<Option<PathBuf>, String> {
        Ok(self.kept.lock().unwrap().clone())
    }
    fn install(
        &self,
        stage: VerifiedStage,
        _: Option<&str>,
        _: &PublisherPolicy,
        proceed: &dyn Fn() -> bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Open, Blocked> {
        assert_eq!(fs::read(stage.artifact_path()).unwrap(), BYTES);
        if let Some(meanwhile) = self.preparing.lock().unwrap().take() {
            meanwhile();
        }
        if cancelled() || !proceed() {
            return Err("the move was cancelled".into());
        }
        if let Some(meanwhile) = self.setting_up.lock().unwrap().take() {
            meanwhile();
        }
        if self.broken_setup.load(Ordering::SeqCst) {
            return Err("the disk is full".into());
        }
        self.put(stage.tag().version(), *self.setup.lock().unwrap());
        let computer = self.itself.clone();
        Ok(Box::new(move || {
            computer
                .upgrade()
                .unwrap()
                .launch(Path::new("EVB Viewer"))
                .map_err(|reason| Blocked::new(Problem::DidNotStart, reason))
        }))
    }
    fn launch(&self, app: &Path) -> Result<(), String> {
        assert_eq!(app, Path::new("EVB Viewer"));
        let start = self.installed.lock().unwrap().as_ref().unwrap().1;
        if start == Start::Refused {
            return Err("it does not start".into());
        }
        self.starts.fetch_add(1, Ordering::SeqCst);
        if start != Start::Silent {
            self.claim();
        }
        if start == Start::Dies {
            // A crash leaves the id.
            self.claim.lock().unwrap().take();
        }
        Ok(())
    }
}

/// EVB Viewer Next, up to date, on a computer beside EVB Viewer's own feed.
struct Moving {
    probe: Arc<Probe>,
    server: Server,
    computer: Arc<Computer>,
    app: Box<Updates>,
}

impl Moving {
    fn new(native: bool) -> Self {
        Self::of(VERSION, native)
    }

    fn of(next: &str, native: bool) -> Self {
        let (probe, server) = (Probe::new(), feed());
        publish_evb_viewer(&server, native);
        let computer = Computer::at(&probe);
        let mut app = probe.start(&server, next);
        app.follow(
            updater_of(&server, Channel::Stable),
            Ok(Arc::new(successor::Successor {
                place: computer.clone(),
                profile: probe.root.path().to_owned(),
                target: computer.profile.clone(),
                patience: std::time::Duration::from_millis(600),
            })),
        );
        Self {
            probe,
            server,
            computer,
            app,
        }
    }

    fn check(&mut self) -> Event {
        let job = self.app.check().unwrap();
        self.app.finish(job.run())
    }

    fn ready(&mut self) {
        assert_eq!(self.check(), Event::Available);
        let job = self.app.download(|_| {}).unwrap();
        assert_eq!(self.app.finish(job.run()), Event::Ready);
        assert_eq!(self.app.state(), &State::Ready(release(SUCCESSOR)));
    }

    fn install(&mut self) -> Event {
        let ticket = self.app.begin_install().unwrap();
        let job = preserved(&mut self.app, ticket);
        self.app.finish(job.run())
    }

    fn starts(&self) -> usize {
        self.computer.starts.load(Ordering::SeqCst)
    }

    fn handover(&self) -> bool {
        self.probe.root.path().join(HANDOVER_FILE).exists()
    }

    fn downloaded(&self) -> bool {
        self.server
            .requests()
            .iter()
            .any(|(url, _)| url.ends_with("-setup.exe"))
    }

    /// Next keeps working and nothing counts as a failed update of it.
    fn stays(&self) {
        assert!(self.app.accepts_mutations());
        assert!(!self.handover());
        self.probe.uncharged();
    }
}

#[test]
fn next_installs_evb_viewer_hands_over_and_exits() {
    let mut moving = Moving::new(true);
    moving.ready();
    moving.stays();
    assert_eq!(moving.starts(), 0);
    assert_eq!(moving.install(), Event::Exit);
    assert!(!moving.app.accepts_mutations());
    assert!(moving.handover());
    assert_eq!(moving.starts(), 1);
    moving.probe.uncharged();
}

/// A Next built after that EVB Viewer has a higher version, and moves to it all the same.
#[test]
fn next_moves_whatever_the_two_versions_are() {
    for next in ["0.1.638-nightly.20261225.1", "0.2.1-nightly.20261230.1"] {
        let mut moving = Moving::of(next, true);
        moving.ready();
        assert_eq!(moving.install(), Event::Exit, "{next}");
        let installed = moving.computer.native().unwrap().version;
        assert_eq!(installed, Some(release(SUCCESSOR)), "{next}");
    }
}

#[test]
fn an_electron_release_is_never_offered_to_next() {
    let mut moving = Moving::new(false);
    assert!(matches!(moving.check(), Event::UpToDate(_)));
    publish_evb_viewer(&moving.server, true);
    assert_eq!(moving.check(), Event::Available);
    // The website is down for EVB Viewer only. That is no failure of Next.
    moving
        .server
        .set("/landing/api/releases/latest", Response::status(503));
    assert!(matches!(moving.check(), Event::UpToDate(_)));
    moving.stays();
}

#[test]
fn next_updates_itself_before_it_moves() {
    let mut moving = Moving::new(true);
    publish(&moving.server, NEWER);
    assert_eq!(moving.check(), Event::Available);
    assert!(
        matches!(moving.app.state(), State::Available(offer, _) if offer.tag == release(NEWER))
    );
}

/// It comes out while EVB Viewer is already downloaded.
#[test]
fn next_asks_its_own_feed_once_more_before_it_moves() {
    let mut moving = Moving::new(true);
    moving.ready();
    // Two outages: the website's own, and that of a proxy in front of it.
    for outage in [502, 503] {
        moving.server.set(LATEST, Response::status(outage));
        assert!(matches!(moving.install(), Event::Refused(_)), "{outage}");
        // Nothing is lost, it only has to be tried again.
        assert_eq!(moving.app.state(), &State::Ready(release(SUCCESSOR)));
        moving.stays();
    }
    publish(&moving.server, NEWER);
    assert_eq!(moving.install(), Event::Available);
    assert!(
        matches!(moving.app.state(), State::Available(offer, _) if offer.tag == release(NEWER))
    );
    assert!(moving.computer.native().is_none());
    assert_eq!(moving.starts(), 0);
    moving.stays();
}

/// The choice was made for EVB Viewer. Next can update itself.
#[test]
fn a_newer_next_does_not_inherit_the_choice_of_an_own_copy() {
    let mut moving = Moving::new(true);
    let own = Arc::new(Computer {
        root: moving.probe.root.path().join("own"),
        ..Computer::default()
    });
    *moving.computer.others.lock().unwrap() = Some([Computer::at(&moving.probe), own]);
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "Permission denied");
    *moving.computer.obstacle.lock().unwrap() = Some(obstacle);
    assert_eq!(moving.check(), Event::Available);
    let download = moving.app.download_by(Way::ForMe, |_| {}).unwrap();
    assert_eq!(moving.app.finish(download.run()), Event::Ready);
    assert_eq!(moving.app.way(), &Way::ForMe);

    publish(&moving.server, NEWER);
    assert_eq!(moving.install(), Event::Available);
    assert_eq!(moving.app.way(), &Way::Itself);
    let download = moving.app.download(|_| {}).unwrap();
    assert_eq!(moving.app.finish(download.run()), Event::Ready);
    assert_eq!(moving.app.state(), &State::Ready(release(NEWER)));
    assert!(moving.probe.dir.exists());
    moving.stays();
}

#[test]
fn a_website_without_any_next_does_not_hold_the_move_back() {
    let mut moving = Moving::new(true);
    moving.server.set(LATEST, none_eligible());
    moving.ready();
    assert_eq!(moving.install(), Event::Exit);
}

#[test]
fn the_move_waits_fourteen_days_for_a_silent_feed_and_no_longer() {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let mut moving = Moving::new(true);
    let record = moving.probe.root.path().join(FEED_SILENCE_FILE);
    let silent_for = |days: i64| {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
        fs::write(&record, format!(r#"{{"since":{}}}"#, now - days * DAY)).unwrap();
    };
    // Without a network nothing counts.
    moving.server.set(LATEST, Response::status(503));
    let stable = "/landing/api/releases/latest";
    moving.server.set(stable, Response::status(503));
    assert!(matches!(moving.check(), Event::Refused(_)));
    assert!(!record.exists());
    publish_evb_viewer(&moving.server, true);
    assert!(matches!(moving.check(), Event::Refused(_)));
    assert!(record.exists());
    // One from a clock that was ahead starts again now.
    for days in [13, -1000] {
        silent_for(days);
        assert!(matches!(moving.check(), Event::Refused(_)), "{days}");
    }
    let written: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    assert!(written["since"].as_i64().unwrap() <= now);
    moving.stays();
    // One answer, and the time runs from the beginning.
    silent_for(14);
    publish(&moving.server, VERSION);
    assert_eq!(moving.check(), Event::Available);
    assert!(!record.exists());
    moving.server.set(LATEST, Response::status(503));
    silent_for(14);
    moving.ready();
    // An answer right before the move counts as well, also if the move then stops.
    publish(&moving.server, VERSION);
    moving.server.set(stable, Response::status(503));
    assert!(matches!(moving.install(), Event::Refused(_)));
    assert!(!record.exists());
    publish_evb_viewer(&moving.server, true);
    moving.server.set(LATEST, Response::status(503));
    assert!(matches!(moving.install(), Event::Refused(_)));
    moving.stays();
    silent_for(14);
    assert_eq!(moving.install(), Event::Exit);
}

/// The reader takes the copy when it suits them, and works on until then.
#[test]
fn a_copy_that_a_move_had_to_keep_is_named_until_it_is_gone() {
    let mut moving = Moving::new(true);
    let copy = PathBuf::from("/Caches/displaced-0.app");
    let keep = |moving: &Moving, copy| *moving.computer.kept.lock().unwrap() = copy;
    moving.ready();
    moving.computer.broken_setup.store(true, Ordering::SeqCst);
    keep(&moving, Some(copy.clone()));
    assert_eq!(moving.install(), Event::CopyKept(copy.clone()));
    for _ in 0..2 {
        assert_eq!(moving.app.state(), &State::Idle);
        moving.stays();
        assert_eq!(moving.check(), Event::CopyKept(copy.clone()));
    }
    // A newer Next still goes first.
    publish(&moving.server, NEWER);
    assert_eq!(moving.check(), Event::Available);
    publish(&moving.server, VERSION);
    keep(&moving, None);
    moving.computer.broken_setup.store(false, Ordering::SeqCst);
    moving.ready();
    assert_eq!(moving.install(), Event::Exit);
}

#[test]
fn a_newer_next_that_is_skipped_or_held_back_does_not_end_the_move() {
    for held_back in [false, true] {
        let mut moving = Moving::new(true);
        publish(&moving.server, NEWER);
        assert_eq!(moving.check(), Event::Available);
        if held_back {
            let store = moving.probe.store();
            let _ = store.commit_install(NEWER).unwrap();
            for _ in 0..3 {
                store.record_startup(VERSION).unwrap();
            }
        } else {
            moving.app.set_skipped(Some(NEWER.to_owned()));
        }
        // Until there is an EVB Viewer to move to, all stays as it was.
        publish_evb_viewer(&moving.server, false);
        let event = moving.check();
        if held_back {
            assert_eq!(event, Event::Suppressed);
        } else {
            assert_eq!(event, Event::Available);
            assert!(
                matches!(moving.app.state(), State::Available(offer, _) if offer.tag == release(NEWER))
            );
        }
        publish_evb_viewer(&moving.server, true);
        moving.ready();
        assert_eq!(moving.install(), Event::Exit, "held back: {held_back}");
    }
}

/// Only the newest Next counts, not one that came after the skipped one.
#[test]
fn a_next_after_the_skipped_one_still_goes_before_the_move() {
    let mut moving = Moving::of("0.1.630", true);
    moving.app.set_skipped(Some(VERSION.to_owned()));
    moving.ready();
    publish(&moving.server, NEWER);
    assert_eq!(moving.install(), Event::Available);
    assert!(
        matches!(moving.app.state(), State::Available(offer, _) if offer.tag == release(NEWER))
    );
}

#[test]
fn an_installed_native_evb_viewer_is_only_started() {
    for version in [SUCCESSOR, "0.2.1"] {
        let mut moving = Moving::new(true);
        moving.computer.put(version, Start::Works);
        assert_eq!(moving.check(), Event::Available);
        let job = moving.app.download(|_| {}).unwrap();
        assert_eq!(moving.app.finish(job.run()), Event::Ready);
        assert_eq!(moving.app.state(), &State::Ready(release(version)));
        assert_eq!(moving.starts(), 0);
        assert_eq!(moving.install(), Event::Exit);
        assert!(moving.handover());
        assert_eq!(moving.starts(), 1);
        assert!(!moving.downloaded());
    }
}

#[test]
fn a_newer_personal_successor_is_still_opened_in_its_own_folder() {
    let mut moving = Moving::new(true);
    let own = Arc::new(Computer {
        root: moving.probe.root.path().join("own"),
        profile: moving.computer.profile.clone(),
        ..Computer::default()
    });
    own.put("0.2.1", Start::Works);
    *moving.computer.others.lock().unwrap() = Some([Computer::at(&moving.probe), own.clone()]);
    *moving.computer.obstacle.lock().unwrap() = Some(Blocked::new(
        Problem::NeedsAdministrator,
        "Permission denied",
    ));
    assert_eq!(moving.check(), Event::Available);
    let job = moving.app.download_by(Way::ForMe, |_| {}).unwrap();
    assert_eq!(moving.app.finish(job.run()), Event::Ready);
    assert_eq!(moving.app.state(), &State::Ready(release("0.2.1")));
    assert_eq!(moving.install(), Event::Exit);
    assert_eq!(own.starts.load(Ordering::SeqCst), 1);
    assert_eq!(moving.starts(), 0);
}

#[test]
fn an_older_native_evb_viewer_is_replaced_before_it_starts() {
    let mut moving = Moving::new(true);
    moving.computer.put("0.1.699", Start::Works);
    moving.ready();
    assert!(moving.downloaded());
    assert_eq!(moving.install(), Event::Exit);
    assert_eq!(moving.starts(), 1);
    let installed = moving.computer.native().unwrap().version;
    assert_eq!(installed, Some(release(SUCCESSOR)));
}

#[test]
fn an_installed_evb_viewer_that_does_not_run_is_installed_again() {
    for start in [Start::Refused, Start::Silent, Start::Dies] {
        let mut moving = Moving::new(true);
        moving.computer.put(SUCCESSOR, start);
        moving.ready();
        assert!(!moving.downloaded());
        assert_eq!(moving.install(), Event::Exit, "{start:?}");
        assert!(moving.downloaded() && moving.handover());
    }
}

#[test]
fn a_newer_evb_viewer_that_does_not_run_is_not_replaced_by_an_older_one() {
    for start in [Start::Refused, Start::Silent, Start::Dies] {
        let mut moving = Moving::new(true);
        moving.computer.put("0.2.1", start);
        assert_eq!(moving.check(), Event::Available);
        let job = moving.app.download(|_| {}).unwrap();
        assert_eq!(moving.app.finish(job.run()), Event::Ready);
        assert_eq!(moving.app.state(), &State::Ready(release("0.2.1")));
        // Offering the older release here would only lead back to the broken copy.
        assert_eq!(moving.install(), Event::Ready);
        assert!(matches!(moving.app.way(), Way::CopyDidNotStart { .. }));
        assert!(moving.app.release_page().unwrap().ends_with("0.2.1"));
        moving.stays();
        assert_eq!(
            moving.computer.native().unwrap().version,
            Some(release("0.2.1"))
        );
        assert!(!moving.downloaded());
        moving.computer.put("0.2.1", Start::Works);
        assert_eq!(moving.install(), Event::Exit);
    }
    // It arrives after Next has downloaded the older one.
    let mut moving = Moving::new(true);
    moving.ready();
    assert!(moving.downloaded());
    moving.computer.put("0.2.1", Start::Silent);
    assert_eq!(moving.install(), Event::Ready);
    assert_eq!(moving.app.state(), &State::Ready(release("0.2.1")));
    assert_eq!(moving.starts(), 0);
    let installed = moving.computer.native().unwrap().version;
    assert_eq!(installed, Some(release("0.2.1")));
}

#[test]
fn next_stays_open_until_evb_viewer_runs() {
    for start in [Start::Refused, Start::Silent, Start::Dies] {
        let mut moving = Moving::new(true);
        *moving.computer.setup.lock().unwrap() = start;
        moving.ready();
        let event = moving.install();
        assert!(
            matches!(event, Event::InstallBlocked(Problem::DidNotStart, _)),
            "{start:?}"
        );
        moving.stays();
        // The next try installs it again, and that one runs.
        *moving.computer.setup.lock().unwrap() = Start::Works;
        moving.ready();
        assert_eq!(moving.install(), Event::Exit, "{start:?}");
    }
}

#[test]
fn next_says_that_evb_viewer_cannot_be_installed_before_it_downloads_it() {
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "Permission denied");
    let mut moving = Moving::new(true);
    *moving.computer.obstacle.lock().unwrap() = Some(obstacle.clone());
    assert_eq!(moving.check(), Event::Available);
    assert_eq!(moving.app.obstacle(), Some(&obstacle));
    assert!(moving.app.download(|_| {}).is_none() && !moving.downloaded());
    moving.stays();
    // One that somebody has installed only has to start.
    moving.computer.put(SUCCESSOR, Start::Works);
    moving.ready();
    assert_eq!(moving.install(), Event::Exit);
}

#[test]
fn next_opens_the_image_of_evb_viewer_for_an_administrator() {
    let (probe, server) = (Probe::new(), Server::new());
    publish_mac(&server, VERSION, false);
    publish_mac(&server, SUCCESSOR, true);
    let place = Computer::at(&probe);
    let [image, own] = [0; 2].map(|_| Computer::at(&probe));
    *place.others.lock().unwrap() = Some([image.clone(), own]);
    let obstacle = Blocked::new(Problem::NeedsAdministrator, "Permission denied");
    *place.obstacle.lock().unwrap() = Some(obstacle);
    let mut app = probe.start_with(mac_updater(&server, Channel::Nightly), VERSION);
    app.follow(
        mac_updater(&server, Channel::Stable),
        Ok(Arc::new(successor::Successor {
            place: place.clone(),
            profile: probe.root.path().to_owned(),
            target: place.profile.clone(),
            patience: std::time::Duration::from_millis(600),
        })),
    );
    let check = app.check().unwrap();
    assert_eq!(app.finish(check.run()), Event::Available);
    let download = app.download_by(Way::Administrator, |_| {}).unwrap();
    assert_eq!(app.finish(download.run()), Event::Ready);
    assert_eq!(app.state(), &State::Ready(release(SUCCESSOR)));

    // Finder cannot replace an EVB Viewer that runs.
    image.running.store(true, Ordering::SeqCst);
    let ticket = app.begin_install().unwrap();
    let recheck = preserved(&mut app, ticket);
    assert_eq!(app.finish(recheck.run()), Event::Occupied);
    image.running.store(false, Ordering::SeqCst);

    let ticket = app.begin_install().unwrap();
    let recheck = preserved(&mut app, ticket);
    assert_eq!(app.finish(recheck.run()), Event::Exit);
    assert_eq!(image.starts.load(Ordering::SeqCst), 1);
    assert_eq!(place.starts.load(Ordering::SeqCst), 0);
    // Nobody knows yet whether EVB Viewer will be there, so Next stays whole.
    assert!(!probe.root.path().join(HANDOVER_FILE).exists());
    probe.uncharged();
}

#[test]
fn an_evb_viewer_that_runs_has_to_quit_first() {
    let mut moving = Moving::new(true);
    moving.ready();
    moving.computer.running.store(true, Ordering::SeqCst);
    assert_eq!(moving.install(), Event::Occupied);
    assert_eq!(moving.app.state(), &State::Ready(release(SUCCESSOR)));
    moving.stays();
    moving.computer.running.store(false, Ordering::SeqCst);
    // The same, seen by its hold on its profile.
    moving.computer.claim();
    assert_eq!(moving.install(), Event::Occupied);
    moving.stays();
    assert_eq!(moving.starts(), 0);
    moving.computer.claim.lock().unwrap().take();
    assert_eq!(moving.install(), Event::Exit);
}

#[test]
fn a_move_that_fails_leaves_next_as_it_was() {
    let mut moving = Moving::new(true);
    moving.ready();
    moving.computer.broken_setup.store(true, Ordering::SeqCst);
    assert!(matches!(moving.install(), Event::InstallFailed(_)));
    moving.stays();
    moving.computer.broken_setup.store(false, Ordering::SeqCst);
    moving.ready();
    assert_eq!(moving.install(), Event::Exit);
}

/// Runs the move on a thread and stops it where `at` says, so that `meanwhile`
/// can act on the owner as the user would.
fn paused(
    moving: &mut Moving,
    at: impl FnOnce(&Computer) -> &Mutex<Option<Box<dyn FnOnce() + Send>>>,
    meanwhile: impl FnOnce(&mut Moving),
) -> (Event, usize) {
    let (entered, reached) = std::sync::mpsc::channel();
    let (go_on, paused) = std::sync::mpsc::channel::<()>();
    *at(&moving.computer).lock().unwrap() = Some(Box::new(move || {
        entered.send(()).unwrap();
        paused.recv().unwrap();
    }));
    let ticket = moving.app.begin_install().unwrap();
    let job = preserved(&mut moving.app, ticket);
    let told = Arc::new(AtomicUsize::new(0));
    let count = told.clone();
    job.when_cancel_changes(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let worker = std::thread::spawn(move || job.run());
    reached.recv().unwrap();
    meanwhile(moving);
    go_on.send(()).unwrap();
    let event = moving.app.finish(worker.join().unwrap());
    (event, told.load(Ordering::SeqCst))
}

#[test]
fn cancel_before_the_setup_begins_leaves_the_computer_as_it_was() {
    let mut moving = Moving::new(true);
    moving.ready();
    let (event, told) = paused(
        &mut moving,
        |computer| &computer.preparing,
        |moving| {
            assert!(moving.app.can_cancel());
            assert!(moving.app.cancel_install());
        },
    );
    assert_eq!((event, told), (Event::Stale, 0));
    assert_eq!(moving.app.state(), &State::Idle);
    assert!(moving.computer.native().is_none());
    assert_eq!(moving.starts(), 0);
    moving.stays();
    moving.ready();
    assert_eq!(moving.install(), Event::Exit);
}

/// The setup cannot be taken back, so from there on there is no Cancel.
#[test]
fn a_setup_that_has_begun_cannot_be_cancelled() {
    let mut moving = Moving::new(true);
    moving.ready();
    let (event, told) = paused(
        &mut moving,
        |computer| &computer.setting_up,
        |moving| {
            assert!(!moving.app.can_cancel());
            assert!(!moving.app.cancel_install());
            assert_eq!(moving.app.state(), &State::Rechecking(release(SUCCESSOR)));
        },
    );
    assert_eq!((event, told), (Event::Exit, 1));
    assert!(moving.computer.native().is_some());
    assert_eq!(moving.starts(), 1);
}

/// An installed EVB Viewer that does not start is installed again. That can be
/// cancelled until its setup begins.
#[test]
fn cancel_comes_back_when_the_installed_evb_viewer_does_not_start() {
    let mut moving = Moving::new(true);
    moving.computer.put(SUCCESSOR, Start::Refused);
    moving.ready();
    let (event, told) = paused(
        &mut moving,
        |computer| &computer.preparing,
        |moving| {
            assert!(moving.app.can_cancel());
            assert!(moving.app.cancel_install());
        },
    );
    assert_eq!((event, told), (Event::Stale, 2));
    moving.stays();
}

/// As the reader sees it: Next is up to date, but the move is not over.
#[test]
fn a_move_that_was_cut_is_settled_before_evb_viewer_is_offered_again() {
    let mut moving = Moving::new(true);
    let left = |moving: &Moving, how| *moving.computer.unsettled.lock().unwrap() = how;
    left(&moving, Some(Ok(())));
    assert_eq!(moving.check(), Event::Refused(Refusal::Busy));
    let reason = "version 0.1.637 is kept at /Caches/swap.app";
    left(&moving, Some(Err(reason.to_owned())));
    assert_eq!(moving.check(), Event::Unsettled(reason.to_owned()));
    // It can be tried again.
    assert_eq!(moving.app.state(), &State::Idle);
    left(&moving, None);
    assert_eq!(moving.check(), Event::Available);
}

/// The next start of 0.1.630.
fn after_windows_result(probe: &Probe, server: &Server, result: &str) -> Box<Updates> {
    fs::create_dir_all(&probe.dir).unwrap();
    fs::write(probe.dir.join(RESULT_FILE), result).unwrap();
    windows_start(probe, server, |_| Installation::Whole, Duration::ZERO)
}

fn windows_start(
    probe: &Probe,
    server: &Server,
    installation: fn(&Path) -> Installation,
    patience: Duration,
) -> Box<Updates> {
    let launch = Updates::assemble(
        admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
        probe.settings(),
        || updater(server),
        || {
            Ok(Arc::new(windows::Windows {
                dir: probe.dir.clone(),
                install: probe.root.path().join("install"),
                store: probe.store(),
                rights: |_| None,
                repair: |_| None,
                installation,
                setup_runs: || false,
                by_hand: None,
                patience,
                doubted: OnceLock::new(),
            }))
        },
    );
    let Launch::Run(app) = launch else {
        panic!("unexpected yield")
    };
    app
}

#[test]
fn a_windows_result_says_why_and_counts_only_against_a_version_that_ran() {
    let (probe, server) = (Probe::new(), feed());
    for (result, problem, counted) in [
        (
            r#"{"outcome":"installer-failed","version":"0.1.631-nightly.20261220.2","code":1223,"problem":"not-authorized"}"#,
            Some(Problem::NotAuthorized),
            false,
        ),
        (
            r#"{"outcome":"installer-failed","version":"0.1.631-nightly.20261220.2","code":1245,"problem":"needs-sign-in"}"#,
            Some(Problem::NeedsSignIn),
            false,
        ),
        (
            r#"{"outcome":"deferred","version":"0.1.631-nightly.20261220.2","problem":"still-running"}"#,
            Some(Problem::StillRunning),
            false,
        ),
        (
            r#"{"outcome":"replaced","version":"0.1.631-nightly.20261220.2","problem":"changed"}"#,
            Some(Problem::Changed),
            false,
        ),
        (
            r#"{"outcome":"installer-failed","code":2,"problem":"other"}"#,
            Some(Problem::Other),
            true,
        ),
        // From a launcher of 0.1.637 or older, which names no problem.
        (
            r#"{"finished_at_unix":4102444800,"outcome":"replaced","reason":"the staged release was withdrawn","relaunched":true}"#,
            Some(Problem::Changed),
            false,
        ),
        // The new version runs, so whatever stopped its first start is over.
        (
            r#"{"outcome":"installed-unverified","version":"0.1.630","problem":"other"}"#,
            None,
            true,
        ),
        // A newer version than that one was installed by hand since.
        (
            r#"{"outcome":"installer-failed","version":"0.1.629","code":2,"problem":"other"}"#,
            None,
            true,
        ),
        (
            r#"{"outcome":"deferred","version":"0.1.629","problem":"still-running"}"#,
            None,
            true,
        ),
        (
            r#"{"outcome":"rejected","version":"0.1.629","problem":"unverified"}"#,
            None,
            true,
        ),
        (
            r#"{"outcome":"installed-unverified","version":"0.1.629","problem":"other"}"#,
            None,
            true,
        ),
        (
            r#"{"outcome":"installed-unverified","version":"0.1.631","problem":"other"}"#,
            Some(Problem::Other),
            true,
        ),
    ] {
        let _commit = probe.store().commit_install(VERSION).unwrap();
        let app = after_windows_result(&probe, &server, result);
        let report = app.startup_report().unwrap();
        let previous = report.previous_handoff.as_ref().unwrap();
        assert_eq!(previous.problem(), problem, "{result}");
        assert_eq!(report.legacy.is_some(), counted, "{result}");
        let _ = fs::remove_file(probe.store().legacy_marker_path());
    }
}

fn incomplete(_: &Path) -> Installation {
    Installation::Incomplete("cut".into())
}

fn unknown(_: &Path) -> Installation {
    Installation::Unknown("cannot be read".into())
}

/// Setup has put the program in place and not the engine, so the version that was
/// asked for runs. Every start says so until setup has finished. What cannot be
/// read says nothing itself, but the launcher's own word stays.
#[test]
fn a_windows_installation_that_is_not_complete_says_so_until_it_is() {
    const GAVE_UP: &str = r#"{"outcome":"recovery-required","version":"0.1.630","code":2,"attempts":1,"problem":"other"}"#;
    const INSTALLED: &str = r#"{"outcome":"installed","version":"0.1.630"}"#;
    // Without a result: the first native start after an Electron version.
    for (result, installation, problem) in [
        (
            Some(GAVE_UP),
            incomplete as fn(&Path) -> _,
            Some(Problem::Incomplete),
        ),
        (Some(GAVE_UP), unknown, Some(Problem::Other)),
        (Some(GAVE_UP), |_| Installation::Whole, None),
        (Some(INSTALLED), incomplete, Some(Problem::Incomplete)),
        (Some(INSTALLED), unknown, None),
        (None, incomplete, Some(Problem::Incomplete)),
        (None, unknown, None),
        (None, |_| Installation::Whole, None),
    ] {
        let (probe, server) = (Probe::new(), feed());
        let _commit = probe.store().commit_install("0.1.630").unwrap();
        fs::create_dir_all(&probe.dir).unwrap();
        if let Some(result) = result {
            fs::write(probe.dir.join(RESULT_FILE), result).unwrap();
        }
        let start = |installation| {
            let app = windows_start(&probe, &server, installation, Duration::ZERO);
            let report = app.startup_report().unwrap();
            let applied =
                (report.legacy.as_ref()).is_some_and(|marker| marker.installation_applied);
            let previous = report.previous_handoff.as_ref();
            let hidden = applied && !previous.is_some_and(PreviousHandoff::unfinished);
            (previous.and_then(PreviousHandoff::problem), hidden)
        };
        for _ in 0..2 {
            let (found, hidden) = start(installation);
            assert_eq!(found, problem, "{result:?}");
            // The notice is not shown for a version that counts as installed.
            assert!(problem.is_none() || !hidden, "{result:?}");
        }
        assert_eq!(start(|_| Installation::Whole).0, None, "{result:?}");
        assert!(!probe.dir.join(RESULT_FILE).exists());
    }
}

/// The next start of 0.1.630 while `installation` says what `now` holds.
fn start_beside_setup(
    probe: &Probe,
    server: &Server,
    installation: fn(&Path) -> Installation,
    patience: Duration,
) -> Box<Updates> {
    let app = windows_start(probe, server, installation, patience);
    let previous = &app.startup_report().unwrap().previous_handoff;
    assert_eq!(previous, &Some(PreviousHandoff::Finalizing));
    app
}

/// The user can open the app while setup proves the last files. That is no reason
/// to say that the installation is not complete.
#[test]
fn a_windows_setup_that_still_works_is_no_incomplete_installation() {
    static NOW: Mutex<Installation> = Mutex::new(Installation::AtWork);
    let hour = Duration::from_secs(60 * 60);
    let cut = || Installation::Incomplete("cut".into());
    for (first, patience, then, problem) in [
        (
            Installation::AtWork,
            Duration::ZERO,
            Installation::Whole,
            None,
        ),
        (
            Installation::AtWork,
            Duration::ZERO,
            cut(),
            Some(Problem::Incomplete),
        ),
        // This session does not see a setup in another one.
        (cut(), hour, Installation::Whole, None),
    ] {
        *NOW.lock().unwrap() = first;
        let (probe, server) = (Probe::new(), feed());
        let _commit = probe.store().commit_install("0.1.630").unwrap();
        let now = |_: &Path| NOW.lock().unwrap().clone();
        let mut app = start_beside_setup(&probe, &server, now, patience);
        // No page has to be drawn for it, and none settles it.
        assert!(app.confirm_start().is_none());
        let look = app.look_again().unwrap();
        assert_eq!(look(), Ok(None));

        *NOW.lock().unwrap() = then;
        let report = app.settle_handoff(look().unwrap().unwrap()).unwrap();
        let previous = report.previous_handoff.as_ref();
        assert_eq!(previous.and_then(PreviousHandoff::problem), problem);
        assert_eq!(previous.is_none(), problem.is_none());
        // From now on the last update is in nobody's way.
        assert!(app.look_again().is_none());
        let job = app.check().unwrap();
        assert_eq!(app.finish(job.run()), Event::Available);
    }
}

/// The old program can be the one that runs beside an update that was cut. It must
/// not be counted against the version that it was to become.
#[test]
fn an_unfinished_windows_setup_counts_against_no_version() {
    static NOW: Mutex<Installation> = Mutex::new(Installation::AtWork);
    const NEXT: &str = "0.1.631-nightly.20261220.2";
    let result = format!(
        r#"{{"outcome":"recovery-required","version":"{NEXT}","code":2,"problem":"other"}}"#
    );
    let now = |_: &Path| NOW.lock().unwrap().clone();
    for late in [false, true] {
        for (state, problem) in [
            (Installation::Incomplete("cut".into()), Problem::Incomplete),
            (
                Installation::Unknown("cannot be read".into()),
                Problem::Other,
            ),
        ] {
            let (probe, server) = (Probe::new(), feed());
            let _commit = probe.store().commit_install(NEXT).unwrap();
            fs::create_dir_all(&probe.dir).unwrap();
            fs::write(probe.dir.join(RESULT_FILE), &result).unwrap();
            let start = || windows_start(&probe, &server, now, Duration::ZERO);
            *NOW.lock().unwrap() = if late {
                Installation::AtWork
            } else {
                state.clone()
            };
            let mut app = start();
            if late {
                // The start that is counted so far is not told as a failed one.
                assert!(app.startup_report().unwrap().legacy.is_some());
                assert!(app.told_report().is_none());
                let look = app.look_again().unwrap();
                *NOW.lock().unwrap() = state.clone();
                app.settle_handoff(look().unwrap().unwrap()).unwrap();
            }
            let report = app.told_report().unwrap();
            let previous = report.previous_handoff.as_ref().unwrap();
            assert_eq!(previous.problem(), Some(problem), "{late}");
            assert!(report.legacy.is_none(), "{late}");
            assert!(probe.store().legacy_marker().is_none(), "{late}");
            // Neither held back nor discarded after three more starts.
            for _ in 0..3 {
                app = start();
                assert!(app.startup_report().unwrap().legacy.is_none());
            }
            let job = app.check().unwrap();
            assert_eq!(app.finish(job.run()), Event::Available, "{late}");
        }
    }

    // A request for the version that runs is another one, and stays.
    *NOW.lock().unwrap() = Installation::Incomplete("cut".into());
    let (probe, server) = (Probe::new(), feed());
    let _commit = probe.store().commit_install("0.1.630").unwrap();
    fs::create_dir_all(&probe.dir).unwrap();
    fs::write(probe.dir.join(RESULT_FILE), &result).unwrap();
    let app = windows_start(&probe, &server, now, Duration::ZERO);
    assert!(app.startup_report().unwrap().legacy.is_some());
}

/// A check that comes first must not take the outcome away from the one who tells
/// it.
#[test]
fn a_check_leaves_the_result_to_the_look_that_tells_it() {
    static NOW: Mutex<Installation> = Mutex::new(Installation::AtWork);
    *NOW.lock().unwrap() = Installation::AtWork;
    let (probe, server) = (Probe::new(), feed());
    fs::create_dir_all(&probe.dir).unwrap();
    let path = probe.dir.join(RESULT_FILE);
    let result =
        r#"{"outcome":"installer-failed","version":"0.1.632","code":2,"problem":"no-space"}"#;
    fs::write(&path, result).unwrap();
    let now = |_: &Path| NOW.lock().unwrap().clone();
    let mut app = start_beside_setup(&probe, &server, now, Duration::ZERO);
    let look = app.look_again().unwrap();
    *NOW.lock().unwrap() = Installation::Whole;
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Refused(Refusal::Busy));

    let settled = look().unwrap().unwrap();
    // An app that ends here tells it at the next start.
    assert!(path.exists());
    let report = app.settle_handoff(settled).unwrap();
    let previous = report.previous_handoff.as_ref().unwrap();
    assert_eq!(previous.problem(), Some(Problem::NoSpace));
    assert!(!path.exists());
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Available);
}

/// Neither a copy that still waits for its first page nor an app or an image that
/// did not open is a setup at work or an installation that is not complete.
#[test]
fn the_own_copy_of_a_user_never_waits_for_a_setup() {
    let previous: [fn() -> PreviousHandoff; 3] = [
        || PreviousHandoff::Finalizing,
        || PreviousHandoff::NotOpened(Problem::DidNotStart, "the copy".into()),
        || PreviousHandoff::NotOpened(Problem::NotOpened, "the image".into()),
    ];
    for previous in previous {
        let (probe, server) = (Probe::new(), feed());
        *probe.attempted.lock().unwrap() = None;
        *probe.newer_copy.lock().unwrap() = Some(VERSION);
        *probe.previous.lock().unwrap() = Some(previous());
        let previous = previous();
        let mut app = probe.start(&server, "0.1.630");
        assert!(app.look_again().is_none(), "{previous:?}");
        let told = app.told_report().unwrap().previous_handoff.as_ref();
        assert_eq!(told, Some(&previous));
        assert!(!previous.unfinished());
        let job = app.check().unwrap();
        assert_eq!(app.finish(job.run()), Event::Ready, "{previous:?}");
        assert_eq!(app.way(), &Way::NewerCopy(false));
        let awaited = previous == PreviousHandoff::Finalizing;
        assert_eq!(app.confirm_start().is_some(), awaited);
    }
}

/// No setup is there that could end it, so the reader is told and can go on.
#[test]
fn a_result_that_stays_unreadable_is_told_and_checks_go_on() {
    static NOW: Mutex<Installation> = Mutex::new(Installation::AtWork);
    *NOW.lock().unwrap() = Installation::AtWork;
    let (probe, server) = (Probe::new(), feed());
    let now = |_: &Path| NOW.lock().unwrap().clone();
    let mut app = start_beside_setup(&probe, &server, now, Duration::ZERO);
    let look = app.look_again().unwrap();
    // A folder in its place cannot be read as a file.
    let path = probe.dir.join(RESULT_FILE);
    fs::create_dir_all(&path).unwrap();
    *NOW.lock().unwrap() = Installation::Whole;
    app.settle_handoff(look().unwrap().unwrap()).unwrap();
    let previous = &app.told_report().unwrap().previous_handoff;
    assert!(matches!(previous, Some(PreviousHandoff::Unsettled(_))));
    assert!(path.exists() && app.look_again().is_none());
    let job = app.check().unwrap();
    assert_eq!(app.finish(job.run()), Event::Available);
}

/// A start that cannot be recorded has told nobody, so the next one still can.
#[cfg(unix)]
#[test]
fn a_start_gives_up_the_result_only_after_it_is_recorded() {
    use std::os::unix::fs::PermissionsExt as _;
    let (probe, server) = (Probe::new(), feed());
    let _commit = probe.store().commit_install("0.1.631").unwrap();
    let mode = |mode| {
        fs::set_permissions(probe.root.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    fs::create_dir_all(&probe.dir).unwrap();
    let path = probe.dir.join(RESULT_FILE);
    let result =
        r#"{"outcome":"installer-failed","version":"0.1.631","code":2,"problem":"no-space"}"#;
    fs::write(&path, result).unwrap();
    let start = || windows_start(&probe, &server, |_| Installation::Whole, Duration::ZERO);
    mode(0o500);
    let app = start();
    mode(0o700);
    assert!(matches!(app.state(), State::Disabled(Disabled::Health(_))));
    assert!(path.exists());

    let app = start();
    let previous = app.startup_report().unwrap().previous_handoff.as_ref();
    let problem = previous.and_then(PreviousHandoff::problem);
    assert_eq!(problem, Some(Problem::NoSpace));
    assert!(!path.exists());
}

/// Setup has perhaps only unpacked so far, so the folder is still whole.
#[test]
fn nothing_is_staged_or_handed_over_beside_a_windows_setup() {
    static RUNS: AtomicBool = AtomicBool::new(false);
    let runs = |now| RUNS.store(now, Ordering::SeqCst);
    let (probe, server) = (Probe::new(), feed());
    let install = probe.root.path().join("install");
    fs::create_dir(&install).unwrap();
    fs::write(install.join(LAUNCHER_EXECUTABLE), BYTES).unwrap();
    let launch = Updates::assemble(
        admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
        probe.settings(),
        || updater(&server),
        || {
            Ok(Arc::new(windows::Windows {
                dir: probe.dir.clone(),
                install,
                store: probe.store(),
                rights: |_| None,
                repair: |_| None,
                installation: |_| Installation::Whole,
                setup_runs: || RUNS.load(Ordering::SeqCst),
                by_hand: None,
                patience: Duration::ZERO,
                doubted: OnceLock::new(),
            }))
        },
    );
    let Launch::Run(mut app) = launch else {
        panic!("unexpected yield")
    };
    let check = |app: &mut Updates| {
        let job = app.check().unwrap();
        assert_eq!(app.finish(job.run()), Event::Available);
        app.obstacle().map(|blocked| blocked.problem)
    };
    runs(true);
    assert_eq!(check(&mut app), Some(Problem::Busy));

    // It starts after the offer.
    runs(false);
    assert_eq!(check(&mut app), None);
    let job = app.download(|_| {}).unwrap();
    runs(true);
    assert_eq!(app.finish(job.run()), Event::Refused(Refusal::Busy));
    assert!(!probe.dir.join(staged()).exists());

    // It starts after the download.
    runs(false);
    app.dismiss_offer();
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    runs(true);
    let blocked = app.finish(job.run());
    assert!(
        matches!(blocked, Event::InstallBlocked(Problem::Busy, _)),
        "{blocked:?}"
    );
    assert!(!probe.dir.join(HANDOFF_FILE).exists());
    assert!(matches!(app.state(), State::Ready(_)));
}

/// The path of the setup is known only now, and without a repair setup changes nothing.
#[test]
fn a_setup_that_cannot_repair_itself_does_not_close_the_app() {
    let (probe, server) = (Probe::new(), feed());
    let install = probe.root.path().join("install");
    fs::create_dir(&install).unwrap();
    fs::write(install.join(LAUNCHER_EXECUTABLE), BYTES).unwrap();
    let launch = Updates::assemble(
        admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
        probe.settings(),
        || updater(&server),
        || {
            Ok(Arc::new(windows::Windows {
                dir: probe.dir.clone(),
                install,
                store: probe.store(),
                rights: |_| None,
                repair: |setup| {
                    assert!(setup.ends_with(staged()), "{}", setup.display());
                    Some(Blocked::new(Problem::ByHand, "too long"))
                },
                installation: |_| Installation::Whole,
                setup_runs: || false,
                by_hand: None,
                patience: Duration::ZERO,
                doubted: OnceLock::new(),
            }))
        },
    );
    let Launch::Run(mut app) = launch else {
        panic!("unexpected yield")
    };
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let job = preserved(&mut app, ticket);
    let blocked = app.finish(job.run());
    assert!(
        matches!(blocked, Event::InstallBlocked(Problem::ByHand, _)),
        "{blocked:?}"
    );
    assert!(!probe.dir.join(HANDOFF_FILE).exists());
    assert!(matches!(app.state(), State::Ready(_)));
}

/// Windows cannot start a setup from there, so the app must not close for one. It
/// still looks for updates and offers them by hand.
#[test]
fn a_path_that_no_setup_can_use_leaves_the_update_to_the_user() {
    let deep = "a".repeat(230);
    for (dir, by_hand, offered) in [
        (None, None, None),
        (Some(deep.as_str()), None, Some(Problem::ByHand)),
        (None, Some("another name"), Some(Problem::ByHand)),
    ] {
        let (probe, server) = (Probe::new(), feed());
        let launch = Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
            probe.settings(),
            || updater(&server),
            || {
                Ok(Arc::new(windows::Windows {
                    dir: dir.map_or(probe.dir.clone(), |deep| probe.dir.join(deep)),
                    install: probe.root.path().join("install"),
                    store: probe.store(),
                    rights: |_| None,
                    repair: |_| None,
                    installation: |_| Installation::Whole,
                    setup_runs: || false,
                    by_hand: by_hand.map(str::to_owned),
                    patience: Duration::ZERO,
                    doubted: OnceLock::new(),
                }))
            },
        );
        let Launch::Run(mut app) = launch else {
            panic!("unexpected yield")
        };
        let job = app.check().unwrap();
        assert_eq!(app.finish(job.run()), Event::Available);
        assert_eq!(app.obstacle().map(|blocked| blocked.problem), offered);
        assert!(app.release_page().is_some());
    }
}

/// When a launcher finished, in the seconds it writes. The version was asked for
/// half a second after `SAME_SECOND`.
const SAME_SECOND: i64 = 1_766_500_000;
const NEXT_SECOND: i64 = SAME_SECOND + 1;
const HOUR_BEFORE: i64 = SAME_SECOND - 60 * 60;

fn ask_for(probe: &Probe, version: &str) {
    let store = HealthStore::with_clock(probe.settings().profile_dir, || SAME_SECOND * 1000 + 500);
    let _commit = store.commit_install(version).unwrap();
}

/// From a launcher that did not say which version it was to install.
#[test]
fn an_old_windows_result_is_about_the_version_that_was_asked_for_before_it() {
    for (asked, finished, told) in [
        (Some("0.1.629"), NEXT_SECOND, false),
        (Some("0.1.630"), NEXT_SECOND, false),
        (Some("0.1.631"), NEXT_SECOND, true),
        // It can be about any version.
        (None, NEXT_SECOND, true),
        // Nobody can say which of the two came first.
        (Some("0.1.629"), SAME_SECOND, true),
        (Some("0.1.629"), HOUR_BEFORE, true),
    ] {
        let (probe, server) = (Probe::new(), feed());
        if let Some(version) = asked {
            ask_for(&probe, version);
        }
        let result = format!(
            r#"{{"finished_at_unix":{finished},"outcome":"installer-failed","code":2,"relaunched":true}}"#
        );
        let app = after_windows_result(&probe, &server, &result);
        let report = app.startup_report().unwrap();
        let problem = report.previous_handoff.as_ref().unwrap().problem();
        assert_eq!(
            problem,
            told.then_some(Problem::Other),
            "{asked:?} {finished}"
        );
    }
}

/// None of these results counts against its own version. A request for another
/// version stays, and this start counts for it.
#[test]
fn a_result_withdraws_only_the_request_it_is_about() {
    for (named, finished, withdrawn) in [
        (Some(NEWER), NEXT_SECOND, true),
        (Some(VERSION), NEXT_SECOND, false),
        (None, NEXT_SECOND, true),
        (None, SAME_SECOND, false),
        (None, HOUR_BEFORE, false),
    ] {
        let (probe, server) = (Probe::new(), feed());
        ask_for(&probe, NEWER);
        let named = named.map_or_else(String::new, |v| format!(r#""version":"{v}","#));
        let result = format!(
            r#"{{{named}"finished_at_unix":{finished},"outcome":"replaced","problem":"changed"}}"#
        );
        let app = after_windows_result(&probe, &server, &result);
        let left = app.startup_report().unwrap().legacy.as_ref();
        let left = left.map(|left| (&*left.marker.pending_version, left.marker.startup_attempts));
        assert_eq!(left, (!withdrawn).then_some((NEWER, 1.0)), "{result}");
    }

    let refused = Reply::Refused {
        problem: Problem::Busy,
        detail: "locked".into(),
    };
    for attempted in [Some(VERSION), None] {
        let (probe, server) = (Probe::new(), feed());
        ask_for(&probe, NEWER);
        *probe.previous.lock().unwrap() = Some(PreviousHandoff::Linux(refused.clone()));
        *probe.attempted.lock().unwrap() = attempted;
        let app = probe.start(&server, "0.1.630");
        let left = app.startup_report().unwrap().legacy.as_ref().unwrap();
        assert_eq!(left.marker.pending_version, NEWER, "{attempted:?}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_result_withdraws_only_the_request_it_is_about() {
    use evb_updater::macos::{JOURNAL_FILE, MacVerifier};
    for (attempted, withdrawn) in [(NEWER, true), (VERSION, false)] {
        let (probe, server) = (Probe::new(), feed());
        let root = probe.root.path().canonicalize().unwrap();
        let (target, dir) = (root.join("empty.app"), root.join("staging"));
        fs::create_dir(&dir).unwrap();
        let journal = serde_json::json!({
            "schema":1, "target":target, "staged":dir.join("swap.app"),
            "old_version":"0.1.630", "new_version":attempted,
            "phase":"not-applied", "reason":"busy"
        });
        fs::write(dir.join(JOURNAL_FILE), journal.to_string()).unwrap();
        ask_for(&probe, NEWER);
        let mac = Arc::new(macos::Mac {
            dir,
            own_copy: None,
            verifier: MacVerifier::new(target),
            settled: Mutex::default(),
        });
        let launch = Updates::assemble(
            admit(Some("direct"), ReleaseTag::parse_version("0.1.630")),
            probe.settings(),
            || updater(&server),
            || Ok(mac),
        );
        let Launch::Run(app) = launch else {
            panic!("unexpected yield")
        };
        let report = app.startup_report().unwrap();
        let problem = report.previous_handoff.as_ref().unwrap().problem();
        assert_eq!(problem, Some(Problem::Busy));
        assert_eq!(report.legacy.is_none(), withdrawn, "{attempted}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_result_is_told_once_and_not_to_a_version_that_is_there() {
    use evb_updater::macos::{JOURNAL_FILE, LOCK_FILE, MacVerifier};
    for (running, told) in [("0.1.630", true), (NEWER, false)] {
        let (probe, server) = (Probe::new(), feed());
        let root = probe.root.path().canonicalize().unwrap();
        let (target, dir) = (root.join("empty.app"), root.join("staging"));
        fs::create_dir(&dir).unwrap();
        let journal = serde_json::json!({
            "schema":1, "target":target, "staged":dir.join("swap.app"),
            "old_version":"0.1.630", "new_version":NEWER,
            "phase":"rolled-back", "reason":"launch-failed"
        });
        fs::write(dir.join(JOURNAL_FILE), journal.to_string()).unwrap();
        for told in [told, false] {
            let mac = Arc::new(macos::Mac {
                dir: dir.clone(),
                own_copy: None,
                verifier: MacVerifier::new(target.clone()),
                settled: Mutex::default(),
            });
            let launch = Updates::assemble(
                admit(Some("direct"), ReleaseTag::parse_version(running)),
                probe.settings(),
                || updater(&server),
                || Ok(mac),
            );
            let Launch::Run(app) = launch else {
                panic!("unexpected yield")
            };
            let previous = &app.startup_report().unwrap().previous_handoff;
            assert_eq!(previous.is_some(), told, "{running}");
        }
        assert!(dir.join(LOCK_FILE).exists() && !dir.join(JOURNAL_FILE).exists());
    }
}

#[test]
fn a_newer_next_is_offered_even_if_a_move_cannot_be_settled() {
    for how in [Ok(()), Err("damaged".to_owned())] {
        let mut moving = Moving::new(true);
        publish(&moving.server, NEWER);
        *moving.computer.unsettled.lock().unwrap() = Some(how);
        assert_eq!(moving.check(), Event::Available);
        assert!(
            matches!(moving.app.state(), State::Available(offer, _) if offer.tag == release(NEWER))
        );
    }
}

impl Job {
    /// Synchronous tests that have no intervening owner action grant the request immediately.
    fn run(self) -> Completion {
        self.run_with(Decision::approve)
    }
}

/// Stop the worker after real preparation, just before the owner decides.
fn waiting(job: Job) -> (Decision, std::thread::JoinHandle<Completion>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        job.run_with(move |decision| {
            let _ = tx.send(decision);
        })
    });
    (
        rx.recv_timeout(Duration::from_secs(10))
            .expect("no prepared handoff"),
        worker,
    )
}

#[test]
fn late_cancel_and_marker_failure_keep_cleanup_on_the_worker() {
    for cancel in [true, false] {
        let (probe, server) = (Probe::new(), feed());
        let mut app = probe.start(&server, "0.1.630");
        ready(&mut app);
        let (entered, cleanup) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        *probe.cleanup.lock().unwrap() = Some(Box::new(move || {
            entered.send(std::thread::current().id()).unwrap();
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
        }));
        let ticket = app.begin_install().unwrap();
        let (decision, worker) = waiting(preserved(&mut app, ticket));
        if cancel {
            assert!(app.cancel_install());
        } else {
            fs::create_dir(probe.store().legacy_marker_path()).unwrap();
        }
        app.authorize(decision);
        assert_eq!(
            cleanup.recv_timeout(Duration::from_secs(10)).unwrap(),
            worker.thread().id()
        );
        assert!(!app.cancel_install() && app.check().is_none());
        assert!(!worker.is_finished());
        resume.send(()).unwrap();
        let event = app.finish(worker.join().unwrap());
        if cancel {
            assert_eq!(event, Event::Stale);
        } else {
            assert!(matches!(event, Event::InstallFailed(_)));
            fs::remove_dir(probe.store().legacy_marker_path()).unwrap();
        }
        assert!(app.accepts_mutations() && !app.stopping());
        probe.uncharged();
    }
}

#[test]
fn losing_the_decision_channel_aborts_without_charging_the_install() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    drop(app);
    drop(decision);
    assert!(matches!(worker.join().unwrap().result, Ok(Done::Cancelled)));
    probe.uncharged();
}

#[test]
fn a_dropped_current_decision_unseals_the_owner_and_allows_a_new_check() {
    let (probe, server) = (Probe::new(), feed());
    let mut app = probe.start(&server, "0.1.630");
    ready(&mut app);
    let ticket = app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut app, ticket));
    drop(decision);
    let event = app.finish(worker.join().unwrap());
    assert!(matches!(event, Event::InstallFailed(_)), "{event:?}");
    assert!(app.accepts_mutations() && app.check().is_some());
    probe.uncharged();
}

#[test]
fn a_dropped_decision_after_the_successor_started_still_exits_once() {
    let mut moving = Moving::new(true);
    moving.ready();
    let ticket = moving.app.begin_install().unwrap();
    let (decision, worker) = waiting(preserved(&mut moving.app, ticket));
    assert_eq!(moving.starts(), 1);
    assert!(!moving.app.can_cancel());
    drop(decision);
    assert_eq!(moving.app.finish(worker.join().unwrap()), Event::Exit);
    assert_eq!(moving.starts(), 1);
    moving.probe.uncharged();
}
