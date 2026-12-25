//! Update health: the Electron marker's compatibility cases
//! (tests/unit/electron/updateHealthMarker.test.ts and the marker half of
//! checkMacShipItInstallInProgress.test.ts), cancel semantics (section 3.6
//! row 9) and the separate candidate evidence of section 13.3 item 4. Every
//! case runs on a real directory.
use evb_updater::health::{
    CANDIDATE_RECORD_FILE, CandidateHealth, CandidateStatus, HealthStore, INSTALL_HANDOFF_GRACE_MS,
    LEGACY_MARKER_FILE, LegacyMarker, SUPPRESSION_TTL_MS, normalize_version,
};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    thread,
};

struct Profile {
    root: tempfile::TempDir,
    clock: Arc<AtomicI64>,
}

impl Profile {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            clock: Arc::new(AtomicI64::new(1_700_000_000_000)),
        }
    }

    fn store(&self) -> HealthStore {
        let clock = Arc::clone(&self.clock);
        HealthStore::with_clock(self.root.path(), move || clock.load(Ordering::SeqCst))
    }

    fn set_now(&self, now: i64) {
        self.clock.store(now, Ordering::SeqCst);
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn marker_json(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.file(LEGACY_MARKER_FILE)).unwrap()).unwrap()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn write(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
}

fn attempts(store: &HealthStore, version: &str) -> Option<f64> {
    store
        .record_startup(version)
        .unwrap()
        .legacy
        .map(|legacy| legacy.marker.startup_attempts)
}

// updateHealthMarker.test.ts

#[test]
fn tracks_failed_startups_until_launch_clears_the_pending_marker() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    for expected in 1..=3 {
        let startup = store.record_startup("2.0.0").unwrap();
        let legacy = startup.legacy.unwrap();
        assert_eq!(legacy.marker.startup_attempts, f64::from(expected));
        assert!(legacy.installation_applied);
    }
    assert_eq!(profile.marker_json()["pendingVersion"], "2.0.0");
    assert_eq!(
        store.suppressed_version("1.0.0").unwrap().as_deref(),
        Some("2.0.0")
    );
    assert_eq!(store.suppressed_version("2.0.0").unwrap(), None);

    let old = store.record_startup("1.0.0").unwrap();
    assert!(!store.record_launch(&old.ticket).unwrap().legacy_cleared);
    let tagged = store
        .record_startup(&format!("2.0.0+{}", "a".repeat(40)))
        .unwrap();
    assert!(store.record_launch(&tagged.ticket).unwrap().legacy_cleared);
    assert_eq!(store.record_startup("2.0.0").unwrap().legacy, None);
    assert!(!profile.file(LEGACY_MARKER_FILE).exists());
}

#[test]
fn reads_a_persisted_marker_and_strips_unknown_fields() {
    let profile = Profile::new();
    write(
        &profile.file(LEGACY_MARKER_FILE),
        r#"{"version":1,"pendingVersion":"2.0.0","installRequestedAt":1234,"startupAttempts":2,"futureField":"ignored"}"#,
    );
    let startup = profile.store().record_startup("1.0.0").unwrap();
    let legacy = startup.legacy.unwrap();
    assert_eq!(
        legacy.marker,
        LegacyMarker {
            pending_version: "2.0.0".into(),
            install_requested_at: 1234.0,
            startup_attempts: 3.0,
        }
    );
    assert!(!legacy.installation_applied);
    // Byte for byte what JSON.stringify(marker, null, 2) writes.
    assert_eq!(
        fs::read_to_string(profile.file(LEGACY_MARKER_FILE)).unwrap(),
        "{\n  \"version\": 1,\n  \"pendingVersion\": \"2.0.0\",\n  \"installRequestedAt\": 1234,\n  \"startupAttempts\": 3\n}"
    );
}

#[test]
fn ignores_a_malformed_marker_without_quarantining_it() {
    let profile = Profile::new();
    write(&profile.file(LEGACY_MARKER_FILE), "{malformed");
    let startup = profile.store().record_startup("1.0.0").unwrap();
    assert_eq!(startup.legacy, None);
    assert_eq!(startup.candidate, CandidateStatus::NotTracked);
    assert_eq!(
        fs::read_to_string(profile.file(LEGACY_MARKER_FILE)).unwrap(),
        "{malformed"
    );
    assert_eq!(profile.names(), [LEGACY_MARKER_FILE]);
}

#[test]
fn counts_relaunches_of_the_old_version_when_the_installer_failed() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    let first = store.record_startup("1.0.0").unwrap().legacy.unwrap();
    assert!(!first.installation_applied);
    assert_eq!(first.marker.pending_version, "2.0.0");
    assert_eq!(first.marker.startup_attempts, 1.0);
    attempts(&store, "1.0.0");
    attempts(&store, "1.0.0");
    assert_eq!(
        store.suppressed_version("1.0.0").unwrap().as_deref(),
        Some("2.0.0")
    );
    // The old version never becomes a candidate.
    assert!(!profile.file(CANDIDATE_RECORD_FILE).exists());
}

#[test]
fn does_not_suppress_the_running_pending_version_when_its_marker_uses_a_release_tag() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store
        .commit_install(&format!("v2.0.0+{}", "a".repeat(40)))
        .unwrap();
    for _ in 0..3 {
        attempts(&store, "1.0.0");
    }
    assert_eq!(store.suppressed_version("2.0.0").unwrap(), None);
}

#[test]
fn preserves_failure_history_when_the_same_downloaded_version_is_retried() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    attempts(&store, "1.0.0");
    attempts(&store, "1.0.0");
    let later = 1_700_000_000_000 + INSTALL_HANDOFF_GRACE_MS + 5_000;
    profile.set_now(later);
    let _ = store.commit_install("2.0.0").unwrap();
    assert_eq!(profile.marker_json()["startupAttempts"], 2);
    // Someone opens the app while this second installation runs.
    let handoff = store.pending_install_handoff("1.0.0", INSTALL_HANDOFF_GRACE_MS, || true);
    assert_eq!(handoff.unwrap().elapsed_ms, 0.0);
    assert_eq!(attempts(&store, "1.0.0"), Some(3.0));
    assert_eq!(
        store.suppressed_version("1.0.0").unwrap().as_deref(),
        Some("2.0.0")
    );

    // Install retries compare the raw version, even when startup treats
    // versions as equivalent after dropping the tag and build suffix.
    let _ = store.commit_install("v2.0.0+build").unwrap();
    assert_eq!(profile.marker_json()["startupAttempts"], 0);
    assert_eq!(profile.marker_json()["installRequestedAt"], later);
    let _ = store.commit_install("3.0.0").unwrap();
    let restarted = store.record_startup("1.0.0").unwrap().legacy.unwrap();
    assert_eq!(restarted.marker.pending_version, "3.0.0");
    assert_eq!(restarted.marker.startup_attempts, 1.0);
}

#[test]
fn serializes_concurrent_startup_accounting() {
    let profile = Profile::new();
    let store = Arc::new(profile.store());
    let _ = store.commit_install("2.0.0").unwrap();
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let store = Arc::clone(&store);
            thread::spawn(move || store.record_startup("1.0.0").unwrap())
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 8.0);
}

#[test]
fn a_healthy_marker_is_not_resurrected() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    let startup = store.record_startup("2.0.0").unwrap();
    assert_eq!(
        startup.legacy.as_ref().unwrap().marker.startup_attempts,
        1.0
    );
    assert!(store.record_launch(&startup.ticket).unwrap().legacy_cleared);
    assert!(!store.record_launch(&startup.ticket).unwrap().legacy_cleared);
    assert_eq!(store.record_startup("2.0.0").unwrap().legacy, None);
    assert!(!profile.file(LEGACY_MARKER_FILE).exists());
}

#[test]
fn leaves_electron_replace_journals_and_backups_alone() {
    let profile = Profile::new();
    let journal = format!("{LEGACY_MARKER_FILE}.evb-atomic-replace.json");
    let backup = format!("{LEGACY_MARKER_FILE}.bak-0123456789abcdef");
    write(&profile.file(&journal), "{}");
    write(&profile.file(&backup), "backup");
    write(
        &profile.file(".0123456789abcdef.tmp"),
        "another store's staged write",
    );
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    let startup = store.record_startup("2.0.0").unwrap();
    store.record_launch(&startup.ticket).unwrap();
    for name in [&journal, &backup, ".0123456789abcdef.tmp"] {
        assert!(profile.file(name).exists(), "{name} was removed");
    }
    assert_eq!(fs::read_to_string(profile.file(&backup)).unwrap(), "backup");
}

// The old schema, read the way Valibot and JSON.parse read it.

#[test]
fn reads_the_marker_exactly_as_the_old_schema_does() {
    let profile = Profile::new();
    let store = profile.store();
    let read = |content: &str| {
        write(&profile.file(LEGACY_MARKER_FILE), content);
        store.legacy_marker()
    };
    let marker = |at: f64, attempts: f64| {
        Some(LegacyMarker {
            pending_version: "2.0.0".into(),
            install_requested_at: at,
            startup_attempts: attempts,
        })
    };
    assert_eq!(
        read(
            r#"{"version":1.0,"pendingVersion":"2.0.0","installRequestedAt":5,"startupAttempts":0}"#
        ),
        marker(5.0, 0.0)
    );
    assert_eq!(
        read(
            r#" {"version":1,"pendingVersion":"1.0.0","pendingVersion":"2.0.0","installRequestedAt":5,"startupAttempts":0} "#
        ),
        marker(5.0, 0.0),
        "the last duplicate key wins"
    );
    for rejected in [
        r#"{"version":2,"pendingVersion":"2.0.0","installRequestedAt":5,"startupAttempts":0}"#,
        r#"{"version":"1","pendingVersion":"2.0.0","installRequestedAt":5,"startupAttempts":0}"#,
        r#"{"version":1,"pendingVersion":2,"installRequestedAt":5,"startupAttempts":0}"#,
        r#"{"version":1,"pendingVersion":"2.0.0","installRequestedAt":"5","startupAttempts":0}"#,
        r#"{"version":1,"pendingVersion":"2.0.0","installRequestedAt":5}"#,
        r#"{"version":1,"pendingVersion":"2.0.0","installRequestedAt":5,"startupAttempts":null}"#,
        r#"[1,"2.0.0",5,0]"#,
        "\u{feff}{\"version\":1,\"pendingVersion\":\"2.0.0\",\"installRequestedAt\":5,\"startupAttempts\":0}",
        "",
    ] {
        assert_eq!(read(rejected), None, "{rejected}");
    }
}

#[test]
fn rewrites_non_integral_numbers_without_losing_them() {
    let profile = Profile::new();
    write(
        &profile.file(LEGACY_MARKER_FILE),
        r#"{"version":1,"pendingVersion":"2.0.0","installRequestedAt":1234.5,"startupAttempts":0.5}"#,
    );
    assert_eq!(attempts(&profile.store(), "1.0.0"), Some(1.5));
    assert_eq!(
        fs::read_to_string(profile.file(LEGACY_MARKER_FILE)).unwrap(),
        "{\n  \"version\": 1,\n  \"pendingVersion\": \"2.0.0\",\n  \"installRequestedAt\": 1234.5,\n  \"startupAttempts\": 1.5\n}"
    );
}

#[test]
fn commit_writes_the_old_format_byte_for_byte() {
    let profile = Profile::new();
    profile.set_now(1_766_160_000_123);
    let _ = profile
        .store()
        .commit_install("0.1.630-nightly.20261219.2")
        .unwrap();
    assert_eq!(
        fs::read_to_string(profile.file(LEGACY_MARKER_FILE)).unwrap(),
        "{\n  \"version\": 1,\n  \"pendingVersion\": \"0.1.630-nightly.20261219.2\",\n  \"installRequestedAt\": 1766160000123,\n  \"startupAttempts\": 0\n}"
    );
    assert_eq!(
        profile.names(),
        [LEGACY_MARKER_FILE],
        "no temporary file is left"
    );
}

#[test]
fn normalizes_versions_like_the_old_app() {
    assert_eq!(normalize_version(" v1.2.3+abc "), "1.2.3");
    assert_eq!(
        normalize_version("V0.1.620-nightly.20261217.1"),
        "0.1.620-nightly.20261217.1"
    );
    assert_eq!(normalize_version("vv1"), "v1");
    assert_eq!(normalize_version("\u{feff}\u{3000}1.0\n"), "1.0");
    assert_eq!(
        normalize_version("\u{85}1.0"),
        "\u{85}1.0",
        "JavaScript does not trim NEL"
    );
    assert_eq!(normalize_version("+meta"), "");
    assert_eq!(normalize_version(""), "");
}

// Seven-day suppression.

#[test]
fn suppression_expires_after_seven_days_and_removes_the_marker() {
    let profile = Profile::new();
    let start = 1_700_000_000_000;
    profile.set_now(start);
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    for _ in 0..3 {
        attempts(&store, "1.0.0");
    }
    assert_eq!(
        store.suppressed_version("1.0.0").unwrap(),
        Some("2.0.0".into())
    );
    profile.set_now(start + SUPPRESSION_TTL_MS - 1);
    assert_eq!(
        store.suppressed_version("1.0.0").unwrap(),
        Some("2.0.0".into())
    );
    profile.set_now(start + SUPPRESSION_TTL_MS);
    assert_eq!(store.suppressed_version("v2.0.0+build").unwrap(), None);
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 3.0);
    assert_eq!(store.suppressed_version("1.0.0").unwrap(), None);
    assert!(!profile.file(LEGACY_MARKER_FILE).exists());
}

const THREE_YEARS_MS: i64 = 3 * 365 * 24 * 60 * 60 * 1000;

#[test]
fn a_request_from_a_clock_that_was_ahead_is_held_back_for_seven_days_only() {
    let profile = Profile::new();
    let now = 1_700_000_000_000;
    profile.set_now(now + THREE_YEARS_MS);
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    for _ in 0..3 {
        attempts(&store, "1.0.0");
    }
    profile.set_now(now);
    let held = || store.suppressed_version("1.0.0").unwrap();
    assert_eq!(held(), Some("2.0.0".into()));
    profile.set_now(now + SUPPRESSION_TTL_MS - 1);
    assert_eq!(held(), Some("2.0.0".into()));
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 3.0);
    profile.set_now(now + SUPPRESSION_TTL_MS);
    assert_eq!(held(), None);
}

#[test]
fn an_installer_asked_for_while_the_clock_was_ahead_is_respected_while_it_runs() {
    let profile = Profile::new();
    let now = 1_700_000_000_000;
    profile.set_now(now + THREE_YEARS_MS);
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    profile.set_now(now);
    let handoff = |runs| store.pending_install_handoff("1.0.0", INSTALL_HANDOFF_GRACE_MS, || runs);
    assert_eq!(handoff(false), None);
    assert_eq!(handoff(true).unwrap().elapsed_ms, 0.0);
    profile.set_now(now + INSTALL_HANDOFF_GRACE_MS - 1);
    assert!(handoff(true).is_some());
    profile.set_now(now + INSTALL_HANDOFF_GRACE_MS);
    assert_eq!(handoff(true), None);
}

#[test]
fn two_relaunches_do_not_suppress() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    attempts(&store, "1.0.0");
    attempts(&store, "1.0.0");
    assert_eq!(store.suppressed_version("1.0.0").unwrap(), None);
    assert!(profile.file(LEGACY_MARKER_FILE).exists());
}

// checkMacShipItInstallInProgress.test.ts, marker half. 13.3 item 5.

#[test]
fn yields_to_a_running_installer_without_charging_the_start() {
    let profile = Profile::new();
    let original = r#"{"version":1,"pendingVersion":"0.1.620-nightly.20261217.1","installRequestedAt":1000000,"startupAttempts":0}"#;
    write(&profile.file(LEGACY_MARKER_FILE), original);
    profile.set_now(1_044_000);
    let store = profile.store();
    let handoff = store
        .pending_install_handoff("0.1.619", INSTALL_HANDOFF_GRACE_MS, || true)
        .unwrap();
    assert_eq!(handoff.pending_version, "0.1.620-nightly.20261217.1");
    assert_eq!(handoff.install_requested_at, 1_000_000.0);
    assert_eq!(handoff.elapsed_ms, 44_000.0);
    assert_eq!(
        fs::read_to_string(profile.file(LEGACY_MARKER_FILE)).unwrap(),
        original
    );
    assert_eq!(profile.names(), [LEGACY_MARKER_FILE]);

    assert_eq!(
        store.pending_install_handoff("0.1.619", INSTALL_HANDOFF_GRACE_MS, || false),
        None
    );
}

#[test]
fn does_not_probe_when_upgraded_expired_or_without_a_marker() {
    let profile = Profile::new();
    let store = profile.store();
    let probes = Cell::new(0);
    let probe = || {
        probes.set(probes.get() + 1);
        true
    };
    assert_eq!(
        store.pending_install_handoff("0.1.619", INSTALL_HANDOFF_GRACE_MS, probe),
        None
    );
    write(&profile.file(LEGACY_MARKER_FILE), "{malformed");
    assert_eq!(
        store.pending_install_handoff("0.1.619", INSTALL_HANDOFF_GRACE_MS, probe),
        None
    );

    write(
        &profile.file(LEGACY_MARKER_FILE),
        r#"{"version":1,"pendingVersion":"0.1.620-nightly.20261217.1","installRequestedAt":1000000,"startupAttempts":0}"#,
    );
    profile.set_now(1_010_000);
    assert_eq!(
        store.pending_install_handoff(
            "v0.1.620-nightly.20261217.1",
            INSTALL_HANDOFF_GRACE_MS,
            probe
        ),
        None
    );
    profile.set_now(1_000_000 + INSTALL_HANDOFF_GRACE_MS);
    assert_eq!(
        store.pending_install_handoff("0.1.619", INSTALL_HANDOFF_GRACE_MS, probe),
        None
    );
    assert_eq!(probes.get(), 0);
}

// Section 3.6 row 9 and 13.3 item 4: only an install that is handed off counts.

#[test]
fn a_cancelled_update_writes_nothing_and_charges_nothing() {
    let profile = Profile::new();
    // Begin update, a note fails to checkpoint, the user chooses Cancel: the
    // quit stops before preservation completes, so commit_install never runs.
    let running = profile.store();
    let startup = running.record_startup("1.0.0").unwrap();
    running.record_launch(&startup.ticket).unwrap();
    drop(running);

    let next = profile.store();
    let startup = next.record_startup("1.0.0").unwrap();
    assert_eq!(startup.legacy, None);
    assert_eq!(startup.candidate, CandidateStatus::NotTracked);
    assert_eq!(next.suppressed_version("1.0.0").unwrap(), None);
    assert!(profile.names().is_empty());
}

#[test]
fn a_handoff_that_never_started_is_retracted() {
    let profile = Profile::new();
    let store = profile.store();
    let commit = store.commit_install("2.0.0").unwrap();
    assert!(store.retract_install(commit).unwrap());
    assert!(profile.names().is_empty());
    assert_eq!(attempts(&profile.store(), "1.0.0"), None);
}

#[test]
fn retraction_keeps_history_it_did_not_create() {
    let profile = Profile::new();
    let store = profile.store();
    let _ = store.commit_install("2.0.0").unwrap();
    attempts(&store, "1.0.0");
    attempts(&store, "1.0.0");
    let retry = store.commit_install("2.0.0").unwrap();
    assert!(!store.retract_install(retry).unwrap());
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 2.0);

    let commit = store.commit_install("3.0.0").unwrap();
    attempts(&store, "1.0.0");
    assert!(
        !store.retract_install(commit).unwrap(),
        "a counted start is history"
    );
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 1.0);
}

#[cfg(unix)]
#[test]
fn a_marker_that_cannot_be_written_refuses_the_install() {
    use std::os::unix::fs::PermissionsExt;
    let profile = Profile::new();
    fs::set_permissions(profile.root.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let result = profile.store().commit_install("2.0.0");
    fs::set_permissions(profile.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.operation, "stage");
    assert!(error.to_string().contains(LEGACY_MARKER_FILE));
    assert!(profile.names().is_empty());
}

// Candidate evidence: launch, inspected restored session, clean next start.

#[test]
fn a_candidate_is_healthy_only_with_all_three_pieces_of_evidence() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();

    let first = profile.store();
    let startup = first.record_startup("2.0.0").unwrap();
    assert!(startup.legacy.as_ref().unwrap().installation_applied);
    assert_eq!(
        startup.candidate,
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
    assert_eq!(startup.ticket.candidate_start(), Some(1));
    profile.set_now(1_700_000_000_100);
    let launch = first.record_launch(&startup.ticket).unwrap();
    assert!(launch.legacy_cleared);
    assert!(!launch.clean_start_recorded);
    assert_eq!(
        launch.candidate,
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
    assert!(!profile.file(LEGACY_MARKER_FILE).exists());
    profile.set_now(1_700_000_000_200);
    assert_eq!(
        first.record_session_inspected(&startup.ticket, 4).unwrap(),
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
    first.record_clean_shutdown(&startup.ticket).unwrap();
    drop(first);

    let second = profile.store();
    let startup = second.record_startup("2.0.0").unwrap();
    assert_eq!(startup.legacy, None);
    assert!(startup.ticket.previous_exit_clean());
    profile.set_now(1_700_000_000_300);
    let launch = second.record_launch(&startup.ticket).unwrap();
    assert!(launch.clean_start_recorded);
    assert_eq!(
        launch.candidate,
        CandidateStatus::Tracked(CandidateHealth::Healthy)
    );

    let record = second.candidate_record().unwrap();
    assert_eq!(
        (record.launch.unwrap().start, record.launch.unwrap().at),
        (1, 1_700_000_000_100)
    );
    let inspection = record.session_inspection.unwrap();
    assert_eq!(
        (inspection.start, inspection.at, inspection.documents),
        (1, 1_700_000_000_200, 4)
    );
    assert_eq!(
        (
            record.clean_start.unwrap().start,
            record.clean_start.unwrap().at
        ),
        (2, 1_700_000_000_300)
    );
    assert_eq!(record.failed_starts, 0);
    second.record_clean_shutdown(&startup.ticket).unwrap();
    drop(second);

    let before = fs::read(profile.file(CANDIDATE_RECORD_FILE)).unwrap();
    let third = profile.store();
    let startup = third.record_startup("2.0.0").unwrap();
    assert_eq!(
        startup.candidate,
        CandidateStatus::Tracked(CandidateHealth::Healthy)
    );
    assert_eq!(
        startup.ticket.candidate_start(),
        None,
        "tracking has stopped"
    );
    third.record_launch(&startup.ticket).unwrap();
    assert_eq!(
        fs::read(profile.file(CANDIDATE_RECORD_FILE)).unwrap(),
        before
    );
}

#[test]
fn a_crash_after_inspection_withholds_the_clean_start() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();

    let first = profile.store();
    let startup = first.record_startup("2.0.0").unwrap();
    first.record_launch(&startup.ticket).unwrap();
    first.record_session_inspected(&startup.ticket, 1).unwrap();
    drop(first); // Crash: no clean shutdown.

    let second = profile.store();
    let startup = second.record_startup("2.0.0").unwrap();
    assert!(!startup.ticket.previous_exit_clean());
    let launch = second.record_launch(&startup.ticket).unwrap();
    assert!(!launch.clean_start_recorded);
    assert_eq!(
        launch.candidate,
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
    assert_eq!(second.candidate_record().unwrap().failed_starts, 1);
    second.record_clean_shutdown(&startup.ticket).unwrap();
    drop(second);

    let third = profile.store();
    let startup = third.record_startup("2.0.0").unwrap();
    assert!(
        third
            .record_launch(&startup.ticket)
            .unwrap()
            .clean_start_recorded
    );
    assert_eq!(
        third.candidate_status("2.0.0"),
        CandidateStatus::Tracked(CandidateHealth::Healthy)
    );
}

#[test]
fn launch_and_inspection_in_one_run_are_not_a_clean_start() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let store = profile.store();
    let startup = store.record_startup("2.0.0").unwrap();
    store.record_session_inspected(&startup.ticket, 0).unwrap();
    store.record_launch(&startup.ticket).unwrap();
    assert!(
        !store
            .record_launch(&startup.ticket)
            .unwrap()
            .clean_start_recorded
    );
    assert_eq!(
        store.candidate_status("2.0.0"),
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
}

#[test]
fn a_shutdown_before_launch_is_a_failed_start() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let first = profile.store();
    let startup = first.record_startup("2.0.0").unwrap();
    first.record_clean_shutdown(&startup.ticket).unwrap();
    drop(first);
    let startup = profile.store().record_startup("2.0.0").unwrap();
    assert!(!startup.ticket.previous_exit_clean());
    assert_eq!(profile.store().candidate_record().unwrap().failed_starts, 1);
}

#[test]
fn a_candidate_that_never_launches_fails_before_any_ui() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    for _ in 0..3 {
        let startup = profile.store().record_startup("2.0.0").unwrap();
        assert_eq!(
            startup.candidate,
            CandidateStatus::Tracked(CandidateHealth::Pending)
        );
    }
    let startup = profile.store().record_startup("2.0.0").unwrap();
    assert_eq!(
        startup.candidate,
        CandidateStatus::Tracked(CandidateHealth::Failing { failed_starts: 3 })
    );
    // The legacy marker still names the running version: not an install failure.
    assert!(startup.legacy.unwrap().installation_applied);

    // A recovery path reads the verdict without writing.
    let before = fs::read(profile.file(CANDIDATE_RECORD_FILE)).unwrap();
    assert_eq!(
        profile.store().candidate_status("v2.0.0"),
        CandidateStatus::Tracked(CandidateHealth::Failing { failed_starts: 3 })
    );
    assert_eq!(
        fs::read(profile.file(CANDIDATE_RECORD_FILE)).unwrap(),
        before
    );
}

#[test]
fn the_old_version_relaunching_starts_no_candidate() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let startup = profile.store().record_startup("1.0.0").unwrap();
    assert_eq!(startup.candidate, CandidateStatus::NotTracked);
    assert_eq!(startup.ticket.candidate_start(), None);
    assert_eq!(profile.names(), [LEGACY_MARKER_FILE]);
}

#[test]
fn the_next_candidate_replaces_the_previous_record() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let store = profile.store();
    let startup = store.record_startup("2.0.0").unwrap();
    store.record_launch(&startup.ticket).unwrap();
    let _ = store.commit_install("3.0.0").unwrap();
    store.record_clean_shutdown(&startup.ticket).unwrap();
    drop(store);

    let store = profile.store();
    let startup = store.record_startup("3.0.0").unwrap();
    assert_eq!(startup.ticket.candidate_start(), Some(1));
    let record = store.candidate_record().unwrap();
    assert_eq!(record.candidate_version, "3.0.0");
    assert_eq!(
        (record.starts, record.failed_starts, record.launch),
        (1, 0, None)
    );
    assert_eq!(store.candidate_status("2.0.0"), CandidateStatus::NotTracked);
}

#[test]
fn an_unreadable_record_is_kept_until_the_next_candidate_begins() {
    let profile = Profile::new();
    write(&profile.file(CANDIDATE_RECORD_FILE), "{truncated");
    let startup = profile.store().record_startup("2.0.0").unwrap();
    assert_eq!(startup.candidate, CandidateStatus::Unreadable);
    assert_eq!(
        fs::read_to_string(profile.file(CANDIDATE_RECORD_FILE)).unwrap(),
        "{truncated"
    );

    write(
        &profile.file(CANDIDATE_RECORD_FILE),
        r#"{"version":2,"candidateVersion":"2.0.0"}"#,
    );
    assert_eq!(
        profile.store().candidate_status("2.0.0"),
        CandidateStatus::Unreadable
    );

    let _ = profile.store().commit_install("2.0.0").unwrap();
    let startup = profile.store().record_startup("2.0.0").unwrap();
    assert_eq!(
        startup.candidate,
        CandidateStatus::Tracked(CandidateHealth::Pending)
    );
    assert_eq!(profile.store().candidate_record().unwrap().starts, 1);
}

#[test]
fn evidence_from_an_earlier_start_is_ignored() {
    let profile = Profile::new();
    let _ = profile.store().commit_install("2.0.0").unwrap();
    let store = profile.store();
    let stale = store.record_startup("2.0.0").unwrap().ticket;
    let current = profile.store().record_startup("2.0.0").unwrap().ticket;
    assert!(!store.record_launch(&stale).unwrap().legacy_cleared);
    assert_eq!(store.legacy_marker().unwrap().startup_attempts, 2.0);
    store.record_session_inspected(&stale, 2).unwrap();
    let record = store.candidate_record().unwrap();
    assert_eq!((record.launch, record.session_inspection), (None, None));
    store.record_launch(&current).unwrap();
    assert_eq!(store.candidate_record().unwrap().launch.unwrap().start, 2);
}
