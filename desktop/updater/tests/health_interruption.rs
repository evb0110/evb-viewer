//! Update health under interruption (13.3 item 2: recover after
//! interruption at every step), on a real filesystem with synthetic state.
//! One test kills a child process that rewrites both records in a loop. The
//! others build the exact state each crash point leaves and start again.
use evb_updater::health::{
    CANDIDATE_RECORD_FILE, CandidateHealth, CandidateStatus, HealthStore, LEGACY_MARKER_FILE,
};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CHILD_DIR: &str = "EVB_UPDATE_HEALTH_CHILD_DIR";

struct Profile(tempfile::TempDir);

impl Profile {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn store(&self) -> HealthStore {
        HealthStore::new(self.0.path())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn child(&self, operation: &str) -> Command {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args([
                "child_startup",
                "--exact",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD_DIR, self.0.path())
            .env("EVB_UPDATE_HEALTH_OPERATION", operation)
            .stdout(Stdio::null());
        command
    }

    fn run(&self, operation: &str) {
        assert!(
            self.child(operation).status().unwrap().success(),
            "{operation}"
        );
    }

    fn temporary_names(&self) -> Vec<String> {
        fs::read_dir(self.0.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }
}

fn write(path: &Path, content: &[u8]) {
    fs::write(path, content).unwrap();
}

#[test]
#[ignore = "subprocess for interruption and recovery tests"]
fn child_startup() {
    let Some(directory) = env::var_os(CHILD_DIR) else {
        return;
    };
    let store = HealthStore::new(PathBuf::from(directory));
    let operation = env::var("EVB_UPDATE_HEALTH_OPERATION").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let startup = store.record_startup("2.0.0").unwrap();
        match operation.as_str() {
            "rewrite" => {
                assert!(Instant::now() < deadline, "parent did not kill writer");
                continue;
            }
            "recover" => {
                assert!(startup.legacy.unwrap().installation_applied);
                assert!(matches!(
                    startup.candidate,
                    CandidateStatus::Tracked(CandidateHealth::Failing { .. })
                ));
            }
            "inspect" => {
                let legacy = startup.legacy.unwrap();
                assert!(legacy.installation_applied);
                assert_eq!(legacy.marker.startup_attempts, 3.0);
                assert_eq!(store.legacy_marker(), Some(legacy.marker));
                assert_eq!(startup.ticket.candidate_start(), Some(1));
                assert!(store.record_launch(&startup.ticket).unwrap().legacy_cleared);
                store.record_session_inspected(&startup.ticket, 3).unwrap();
                store.record_clean_shutdown(&startup.ticket).unwrap();
            }
            "relaunch" => {
                assert_eq!(startup.legacy, None);
                assert!(startup.ticket.previous_exit_clean());
                assert!(
                    store
                        .record_launch(&startup.ticket)
                        .unwrap()
                        .clean_start_recorded
                );
            }
            _ => panic!("unknown child operation"),
        }
        return;
    }
}

// Read both complete files independently of the store's tolerant readers.
// Even a missing nullable field or a changed install timestamp must fail.
fn counts(profile: &Profile, requested_at: u64) -> (u64, u64) {
    let read = |name| {
        serde_json::from_slice::<serde_json::Value>(&fs::read(profile.file(name)).unwrap()).unwrap()
    };
    let marker = read(LEGACY_MARKER_FILE);
    let attempts = marker["startupAttempts"].as_u64().unwrap();
    assert_eq!(
        marker,
        serde_json::json!({
            "version": 1, "pendingVersion": "2.0.0",
            "installRequestedAt": requested_at, "startupAttempts": attempts
        })
    );
    let candidate = read(CANDIDATE_RECORD_FILE);
    let starts = candidate["starts"].as_u64().unwrap();
    assert_eq!(
        candidate,
        serde_json::json!({
            "version": 1, "candidateVersion": "2.0.0", "starts": starts,
            "failedStarts": starts - 1, "openStart": {"start": starts, "launched": false},
            "launch": null, "sessionInspection": null, "cleanStart": null
        })
    );
    (attempts, starts)
}

#[test]
fn kills_mid_write_never_tear_either_record() {
    const ROUNDS: u32 = 24;
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    let requested_at = store.legacy_marker().unwrap().install_requested_at as u64;
    // Establish both files before killing writers. The first-creation gap
    // is exercised separately, without racing the filesystem.
    store.record_startup("2.0.0").unwrap();
    let mut before = counts(&profile, requested_at);
    assert_eq!(before, (1, 1));
    let mut staged = [0; 2];
    for round in 0..ROUNDS {
        // Wait for one complete start, then aim at the *next* staging
        // write. The rename may win the race with kill on a fast disk.
        let target = [LEGACY_MARKER_FILE, CANDIDATE_RECORD_FILE][round as usize % 2];
        let prefix = format!(".{target}.");
        let mut progressed = false;
        let mut child = profile.child("rewrite").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if progressed {
                if profile
                    .temporary_names()
                    .iter()
                    .any(|name| name.starts_with(&prefix))
                {
                    break;
                }
            } else {
                progressed = store
                    .candidate_record()
                    .is_some_and(|record| u64::from(record.starts) > before.1);
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("round {round}: writer exited early with {status}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("round {round}: no {target} stage after progress");
            }
            thread::yield_now();
        }
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );

        let after = counts(&profile, requested_at);
        assert!(
            after.0 > before.0 && after.1 > before.1,
            "round {round}: {before:?} -> {after:?}"
        );
        // A kill can leave one extra marker increment *per round*.
        let attempts = after.0 - before.0;
        let starts = after.1 - before.1;
        assert!(
            attempts == starts || attempts == starts + 1,
            "round {round}: {before:?} -> {after:?}"
        );
        before = after;
        let leftovers = profile.temporary_names();
        assert!(leftovers.len() <= 1, "round {round}: {leftovers:?}");
        if let Some(name) = leftovers.first() {
            let index = usize::from(name.starts_with(&format!(".{CANDIDATE_RECORD_FILE}.")));
            staged[index] += 1;
        }
    }
    eprintln!(
        "{ROUNDS} kills left staged writes (marker, candidate) {staged:?}, counts {before:?}"
    );
    profile.run("recover");
    assert_eq!(counts(&profile, requested_at), (before.0 + 1, before.1 + 1));
    assert!(profile.temporary_names().is_empty());
    assert_eq!(
        store.candidate_status("2.0.0"),
        CandidateStatus::Tracked(CandidateHealth::Failing {
            failed_starts: u32::try_from(before.1).unwrap()
        })
    );
}

#[test]
fn an_interrupted_stage_keeps_the_previous_marker() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    profile.store().record_startup("1.0.0").unwrap();
    let staged = format!(".{LEGACY_MARKER_FILE}.dead-0-0.tmp");
    write(
        &profile.file(&staged),
        br#"{"version":1,"pendingVersion":"2.0.0","installRe"#,
    );

    let startup = profile.store().record_startup("1.0.0").unwrap();
    assert_eq!(startup.legacy.unwrap().marker.startup_attempts, 2.0);
    assert!(!profile.file(&staged).exists());
}

#[test]
fn an_interrupted_commit_is_a_cancel() {
    let profile = Profile::new();
    // Staged and synced, never renamed: the installer was never handed off.
    let staged = format!(".{LEGACY_MARKER_FILE}.dead-0-1.tmp");
    write(
        &profile.file(&staged),
        b"{\n  \"version\": 1,\n  \"pendingVersion\": \"2.0.0\",\n  \"installRequestedAt\": 5,\n  \"startupAttempts\": 0\n}",
    );
    let store = profile.store();
    let startup = store.record_startup("1.0.0").unwrap();
    assert_eq!(startup.legacy, None);
    assert_eq!(store.suppressed_version("1.0.0").unwrap(), None);
    assert!(fs::read_dir(profile.0.path()).unwrap().next().is_none());
}

#[test]
fn a_crash_between_the_two_startup_writes_recovers() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let store = profile.store();
    let candidate = profile.file(CANDIDATE_RECORD_FILE);
    // Refuse the candidate rename twice. Each legacy write really commits,
    // and no candidate has ever existed. No successful write is deleted.
    fs::create_dir(&candidate).unwrap();
    let mut expected = store.legacy_marker().unwrap();
    for attempt in 1..=2 {
        let error = store.record_startup("2.0.0").unwrap_err();
        assert_eq!(error.operation, "replace");
        assert_eq!(error.path, candidate);
        expected.startup_attempts = f64::from(attempt);
        assert_eq!(store.legacy_marker(), Some(expected.clone()));
        assert!(candidate.is_dir());
        assert!(profile.temporary_names().is_empty());
    }
    fs::remove_dir(&candidate).unwrap();
    assert_eq!(
        fs::read(&candidate).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    profile.run("inspect");
    assert_eq!(
        fs::read(store.legacy_marker_path()).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    let record = store.candidate_record().unwrap();
    assert_eq!((record.starts, record.failed_starts), (1, 0));
    assert_eq!(record.session_inspection.unwrap().documents, 3);
    assert_eq!(record.open_start, None);
    assert_eq!(record.health(), CandidateHealth::Pending);

    profile.run("relaunch");
    let record = store.candidate_record().unwrap();
    assert_eq!((record.starts, record.failed_starts), (2, 0));
    assert_eq!(record.clean_start.unwrap().start, 2);
    assert_eq!(record.health(), CandidateHealth::Healthy);
}

#[test]
fn a_crash_between_launch_evidence_and_the_marker_removal_recovers() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let store = profile.store();
    let startup = store.record_startup("2.0.0").unwrap();
    let marker = fs::read(profile.file(LEGACY_MARKER_FILE)).unwrap();
    store.record_launch(&startup.ticket).unwrap();
    drop(store);
    // The record holds the launch; the marker removal never happened.
    write(&profile.file(LEGACY_MARKER_FILE), &marker);

    let store = profile.store();
    let startup = store.record_startup("2.0.0").unwrap();
    let legacy = startup.legacy.unwrap();
    assert!(
        legacy.installation_applied,
        "not reported as a failed install"
    );
    assert_eq!(legacy.marker.startup_attempts, 2.0);
    assert_eq!(store.candidate_record().unwrap().failed_starts, 1);
    let launch = store.record_launch(&startup.ticket).unwrap();
    assert!(launch.legacy_cleared);
    assert_eq!(store.candidate_record().unwrap().launch.unwrap().start, 1);
}

#[test]
fn the_sweep_removes_only_this_modules_staged_writes() {
    let profile = Profile::new();
    let ours = [
        format!(".{LEGACY_MARKER_FILE}.dead-0-2.tmp"),
        format!(".{CANDIDATE_RECORD_FILE}.dead-0-3.tmp"),
    ];
    let others = [
        ".0123456789abcdef.tmp".to_owned(),
        format!(".{LEGACY_MARKER_FILE}-other.tmp"),
        format!(".{LEGACY_MARKER_FILE}.recovery.tmp"),
        format!(".{CANDIDATE_RECORD_FILE}.dead-0-3-copy.tmp"),
        format!(".{LEGACY_MARKER_FILE}.dead--3.tmp"),
        format!(".{LEGACY_MARKER_FILE}.dead-0-no.tmp"),
        format!(".{CANDIDATE_RECORD_FILE}.dead-ffffffff-0.tmp"),
        format!(".{CANDIDATE_RECORD_FILE}.dead-00-0.tmp"),
        format!("{LEGACY_MARKER_FILE}.dead.tmp"),
        format!("{LEGACY_MARKER_FILE}.evb-atomic-replace.json"),
    ];
    for name in ours.iter().chain(&others) {
        write(&profile.file(name), b"x");
    }
    let directory = profile.file(&format!(".{LEGACY_MARKER_FILE}.dead-0-4.tmp"));
    fs::create_dir(&directory).unwrap();

    profile.store().record_startup("1.0.0").unwrap();
    for name in &ours {
        assert!(!profile.file(name).exists(), "{name} survived");
    }
    for name in &others {
        assert_eq!(
            fs::read(profile.file(name)).unwrap_or_default(),
            b"x",
            "{name} changed"
        );
    }
    assert!(directory.is_dir());
}
