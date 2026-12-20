//! Only the copied CLI helper runs. No GUI executable, LaunchServices, or signing identity.
#![cfg(all(target_os = "macos", feature = "fixture"))]

use evb_updater::macos::{
    HANDOFF_SCHEMA, HELPER_EXECUTABLE, HELPER_IDENTIFIER, HandoffChannel, HandoffManifest, Journal,
    MacVerifier, Phase, Recovery, acknowledge_launch, fixture, prepare_helper, recover,
};
use evb_updater::{PublisherVerifier, Refusal, Updater};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const OLD: &str = "0.1.1";
const NEW: &str = "0.1.2-nightly.20261219.1";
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

fn make_bundle(path: &Path, version: &str, helper: &str) {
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
            fixture::BUNDLE_ID
        ),
    )
    .unwrap();
    fs::copy("/usr/bin/true", bin.join("fixture")).unwrap();
    fs::copy(helper, bin.join(HELPER_EXECUTABLE)).unwrap();
    sign(&bin.join(HELPER_EXECUTABLE), HELPER_IDENTIFIER);
    sign(path, fixture::BUNDLE_ID);
}

struct Case {
    _root: tempfile::TempDir,
    target: PathBuf,
    stage: PathBuf,
    zip: PathBuf,
}

impl Case {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let target = path.join("Old install.app");
        let stage = path.join("stage");
        let candidate = path.join("New copy.app");
        fs::create_dir(&stage).unwrap();
        make_bundle(&target, OLD, env!("CARGO_BIN_EXE_evb-update-helper"));
        make_bundle(&candidate, NEW, "/usr/bin/true");
        let zip = stage.join(fixture::artifact_name(NEW));
        run(Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&candidate)
            .arg(&zip));
        let manifest = HandoffManifest {
            schema: HANDOFF_SCHEMA,
            target: target.clone(),
            version: NEW.to_owned(),
            channel: HandoffChannel::Nightly,
            cohort: None,
        };
        prepare_helper(
            &stage,
            &manifest,
            &MacVerifier::fixture(target.clone()),
            &fixture::POLICY,
        )
        .unwrap();
        Self {
            _root: root,
            stage,
            target,
            zip,
        }
    }

    fn helper(&self) -> Command {
        let mut command = Command::new(self.stage.join(HELPER_EXECUTABLE));
        command.env(FIXTURE, "1");
        command
    }

    fn start(&self, stop: &str) -> Child {
        let mut child = self
            .helper()
            .arg("--handoff")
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
            ready.contains("\"event\":\"ready\"") && ready.contains(NEW),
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
