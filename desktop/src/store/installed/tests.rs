use super::*;
use crate::store::{
    drill::testing as hooks,
    manifest::{self, Manifest, Revision},
    testing::scratch,
};
use serde_json::json;
use std::{
    process::Command,
    time::{Duration, Instant},
};

const VERSION: &str = "0.0.1-nightly.20261220.2";
const CHILD_ENV: &str = "EVB_TEST_ACTIVATION_ROOT";

struct Copy {
    base: PathBuf,
    profile: PathBuf,
    state: PathBuf,
    root: PathBuf,
    record: PathBuf,
}

impl Copy {
    fn new() -> Self {
        let base = scratch("activation");
        let profile = base.join("EVB Viewer");
        fs::create_dir(&profile).unwrap();
        let state = base.join("evb-viewer-state");
        let root = resolve(&profile, &state).unwrap();
        let record = profile
            .join("native-migration")
            .join(format!("{VERSION}.json"));
        Self {
            base,
            profile,
            state,
            root,
            record,
        }
    }

    fn open(&self) -> io::Result<Option<Activation>> {
        let (root, activation) = prepare_in(
            &self.profile,
            &self.state,
            &ReleaseTag::parse_version(VERSION).unwrap(),
            space::available,
        )?;
        assert_eq!(root, self.root);
        Ok(activation)
    }

    fn document(&self, id: &str) -> PathBuf {
        let dir = self.root.join("documents").join(id);
        fs::create_dir_all(&dir).unwrap();
        let revision = dir.join("r2.pdf");
        fs::write(&revision, b"first bytes + interrupted append").unwrap();
        let mut current = Revision::new(2, "r2.pdf".to_owned(), 11);
        current.witness = Some(witness::content_of_path(&revision, 11).unwrap());
        let mut manifest = Manifest::new("pdf".into(), Some("same.pdf".into()));
        manifest.current = Some(current);
        manifest.next = 3;
        manifest.destination = Some(self.base.join(id).join("same.pdf").to_string_lossy().into());
        fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
        dir
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.base).unwrap();
    }
}

#[test]
fn no_space_or_unavailable_volume_prevents_an_intent_and_state_creation() {
    let copy = Copy::new();
    let build = ReleaseTag::parse_version(VERSION).unwrap();
    let full: fn(&Path) -> io::Result<u64> = |_| Ok(0);
    let denied: fn(&Path) -> io::Result<u64> = |_| Err(io::ErrorKind::PermissionDenied.into());
    for (free, kind) in [
        (full, io::ErrorKind::StorageFull),
        (denied, io::ErrorKind::PermissionDenied),
    ] {
        let result = prepare_in(&copy.profile, &copy.state, &build, free);
        assert_eq!(result.err().unwrap().kind(), kind);
        assert!(!copy.record.exists());
        assert!(!copy.state.exists());
    }
}

#[test]
fn inspect_every_working_copy_before_any_can_be_recovered() {
    let copy = Copy::new();
    let first = copy.document("left");
    let second = copy.document("right");
    let bytes = fs::read(first.join("r2.pdf")).unwrap();
    let bad = second.join("r2.pdf");
    fs::write(&bad, b"wrong bytes").unwrap();
    assert!(copy.open().is_err());
    fs::write(&bad, b"short").unwrap();
    assert!(copy.open().is_err());
    fs::write(&bad, b"first bytes").unwrap();
    let unknown = second.join("future-media.json");
    fs::write(&unknown, b"please keep").unwrap();
    assert!(copy.open().is_err());
    assert_eq!(fs::read(&unknown).unwrap(), b"please keep");
    fs::remove_file(unknown).unwrap();
    assert_eq!(fs::read(first.join("r2.pdf")).unwrap(), bytes);
    assert!(!copy.record.exists());
    let activation = copy.open().unwrap().unwrap();
    assert_eq!(activation.receipt.documents_checked, 2);
    assert_eq!(fs::read(first.join("r2.pdf")).unwrap(), bytes);
    activation.ready(2).unwrap();
    assert!(copy.open().unwrap().is_none());
    // Even a complete receipt never skips later preflight.
    fs::remove_file(&bad).unwrap();
    assert!(copy.open().is_err());
}

#[test]
fn activation_records_renderer_exclusions_without_importing_or_resetting_electron_data() {
    let copy = Copy::new();
    let leveldb = copy.profile.join("Local Storage/leveldb");
    fs::create_dir_all(&leveldb).unwrap();
    let log = leveldb.join("000003.log");
    let opaque = b"\x00assistant.selection.v2\xffprivate-selection\x00assistant.selection\x00assistant.modelFavorites";
    fs::write(&log, opaque).unwrap();
    let pending = copy.open().unwrap().unwrap();
    pending.ready(0).unwrap();
    let record = fs::read_to_string(&copy.record).unwrap();
    let values: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(
        values["excludedRendererPreferences"],
        json!([
            "assistant.selection.v2",
            "assistant.selection",
            "assistant.modelFavorites"
        ])
    );
    assert!(!record.contains("private-selection"));
    assert!(copy.open().unwrap().is_none());
    assert_eq!(fs::read(&log).unwrap(), opaque);
    assert_eq!(fs::read_dir(leveldb).unwrap().count(), 1);
}

#[test]
fn unresolved_references_unknown_drafts_and_corrupt_protection_are_never_consumed() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let original = dir.join("manifest.json");
    let mut manifest = manifest::decode_bytes(&fs::read(&original).unwrap()).unwrap();
    manifest.drafts = Some("drafts-abc.json".into());
    fs::write(&original, manifest::encode_bytes(&manifest)).unwrap();
    assert!(copy.open().is_err());
    let drafts = dir.join("drafts-abc.json");
    fs::write(
        &drafts,
        br#"{"annotationRecovery":{"payload":{"future":2}}}"#,
    )
    .unwrap();
    assert!(copy.open().is_err());
    assert!(drafts.exists());
    manifest.drafts = None;
    let witness = copy.base.join("keep.pdf");
    fs::write(&witness, b"owner bytes").unwrap();
    manifest.pending_publish = Some(manifest::PendingPublish {
        temp: Some(witness.to_string_lossy().into_owned()),
        destination: manifest.destination.clone().unwrap(),
        ..Default::default()
    });
    fs::write(&original, manifest::encode_bytes(&manifest)).unwrap();
    assert!(copy.open().is_err());
    assert_eq!(fs::read(&witness).unwrap(), b"owner bytes");
    manifest.pending_publish = None;
    fs::write(&original, manifest::encode_bytes(&manifest)).unwrap();
    let signed = copy.root.join("signed-originals/book.json");
    fs::create_dir_all(signed.parent().unwrap()).unwrap();
    fs::write(&signed, br#"{"version":7}"#).unwrap();
    assert!(copy.open().is_err());
    fs::remove_file(&signed).unwrap();
    let window = copy.root.join("workspaces/one.json");
    fs::create_dir_all(window.parent().unwrap()).unwrap();
    let checkpoint = json!({"version":1,"tabs":{"tab":{"directory":"missing","view":null}},
        "layout":{"checkpoint":{"version":1,"capturedAt":2,"activePaneId":null,"activeTabId":null,
            "layout":null,"panes":[],"tabs":[]}}})
    .to_string();
    fs::write(&window, &checkpoint).unwrap();
    assert!(copy.open().is_err());
    assert_eq!(fs::read_to_string(&window).unwrap(), checkpoint);
    assert!(!copy.record.exists());
}

#[test]
fn activation_child() {
    let Some(base) = std::env::var_os(CHILD_ENV).map(PathBuf::from) else {
        return;
    };
    let (_, pending) = prepare_in(
        &base.join("EVB Viewer"),
        &base.join("evb-viewer-state"),
        &ReleaseTag::parse_version(VERSION).unwrap(),
        space::available,
    )
    .unwrap();
    pending.unwrap().ready(2).unwrap();
}

#[test]
fn activation_resumes_after_a_real_kill_at_each_durable_boundary() {
    for stage in [
        "profile-checked",
        "manifest-temp-written",
        "profile-intent",
        "profile-prepared",
        "manifest-temp-written#2",
        "profile-ready",
    ] {
        let copy = Copy::new();
        let file = copy.document("book").join("r2.pdf");
        let before = fs::read(&file).unwrap();
        let marker = copy.base.join("reached");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "store::installed::tests::activation_child",
                "--exact",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, &copy.base)
            .env(hooks::PAUSE_ENV, stage)
            .env(hooks::MARKER_ENV, &marker)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !marker.exists() {
            assert!(child.try_wait().unwrap().is_none(), "exited before {stage}");
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timeout at {stage}");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        eprintln!("activation: killed child at {stage}");
        let pending = copy.open().unwrap();
        assert_eq!(pending.is_none(), stage == "profile-ready");
        if let Some(pending) = pending {
            pending.ready(2).unwrap();
        }
        let receipt: Receipt = serde_json::from_slice(&fs::read(&copy.record).unwrap()).unwrap();
        assert_eq!(receipt.restored_documents, Some(2));
        assert_eq!(receipt.documents_checked, 1);
        assert!(copy.open().unwrap().is_none());
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}
