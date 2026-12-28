use super::*;
use crate::store::{
    Store,
    directory::{Change, DocumentDirectory, Init, Mutation, Name, SaveOptions, SaveResult, Source},
    drill::testing as hooks,
    manifest::{self, Manifest, Revision},
    signed,
    testing::scratch,
};
use crate::workspace::checkpoint::Checkpoints;
use serde_json::json;
use std::{
    process::Command,
    time::{Duration, Instant},
};

mod way_back;

const VERSION: &str = "0.0.1-nightly.20261220.2";
const CHILD_ENV: &str = "EVB_TEST_ACTIVATION_ROOT";

/// Abundant free space for ordinary fixtures that are not testing disk exhaustion.
fn plenty(_: &Path) -> io::Result<u64> {
    Ok(1 << 40)
}

struct Copy {
    base: PathBuf,
    profile: PathBuf,
    state: PathBuf,
    root: PathBuf,
    record: PathBuf,
}

impl Copy {
    fn new() -> Self {
        Self::at(scratch("activation"))
    }

    /// And the link to its profile. The app resolves every link before it opens
    /// a profile, also the one that leads to the temporary folder on macOS.
    #[cfg(unix)]
    fn behind_a_link() -> (Self, PathBuf) {
        let copy = Self::at(fs::canonicalize(scratch("activation")).unwrap());
        let spelled = copy.base.join("linked");
        std::os::unix::fs::symlink(&copy.profile, &spelled).unwrap();
        (copy, spelled)
    }

    fn at(base: PathBuf) -> Self {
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
        let (refused, activation) = self.start()?;
        assert!(refused.is_empty(), "{refused:?}");
        Ok(activation)
    }

    fn start(&self) -> io::Result<(BTreeSet<String>, Option<Activation>)> {
        let prepared = self.prepare(None)?;
        assert_eq!(prepared.root, self.root);
        Ok((prepared.refused, prepared.activation))
    }

    fn prepare(&self, spelled: Option<PathBuf>) -> io::Result<Prepared> {
        prepare_in(
            &self.profile,
            Chosen::find_in(&self.profile, spelled, &self.state)?,
            &ReleaseTag::parse_version(VERSION).unwrap(),
            plenty,
        )
    }

    /// The app starts, and only `id` is left alone: opening it changes nothing in its directory.
    fn refuses_only(&self, id: &str) {
        let (refused, _) = self.start().unwrap();
        assert_eq!(refused, BTreeSet::from([id.to_owned()]));
        let store = Store {
            root: self.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let dir = self.root.join("documents").join(id);
        let before = files_in(&dir);
        assert!(DocumentDirectory::open(&store, id).is_err());
        assert_eq!(files_in(&dir), before);
    }

    /// What the start refuses. It must not compare a PDF: a large one would hold up the first window.
    fn refused_without_comparing(&self) -> BTreeSet<String> {
        hooks::on("content-read", || Err(io::Error::other("compared")));
        let (refused, _) = self.start().unwrap();
        hooks::clear();
        refused
    }

    /// The start does not refuse the document and changes none of its files.
    fn accepts_unchanged(&self, id: &str) {
        let dir = self.root.join("documents").join(id);
        let before = files_in(&dir);
        let refused = self.refused_without_comparing();
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(files_in(&dir), before);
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

    /// A window record with one tab for each of `directories`.
    fn window(&self, name: &str, directories: &[&str]) {
        let tabs: serde_json::Map<_, _> = directories
            .iter()
            .map(|id| (format!("tab-{id}"), json!({"directory": id, "view": null})))
            .collect();
        let record = json!({"version":1,"tabs":tabs,
            "layout":{"checkpoint":{"version":1,"capturedAt":2,"activePaneId":null,
                "activeTabId":null,"layout":null,"panes":[],"tabs":[]}}});
        let file = self.root.join("workspaces").join(format!("{name}.json"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, record.to_string()).unwrap();
    }

    /// Every file under the old app's `documents` and `workspaces`, with its bytes.
    fn files(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut found = std::collections::BTreeMap::new();
        let mut dirs = vec![self.root.join("documents"), self.root.join("workspaces")];
        dirs.push(self.root.join("signed-originals"));
        while let Some(dir) = dirs.pop() {
            for name in fsio::list(&dir).unwrap() {
                let path = dir.join(name);
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    found.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        found
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        let removed = fs::remove_dir_all(&self.base);
        // A second panic would end the whole test run and hide the first.
        if !std::thread::panicking() {
            removed.unwrap();
        }
    }
}

#[test]
fn a_full_profile_does_not_refuse_a_session_on_a_roomy_store() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("session", &["book"]);
    let before = copy.files();
    let chosen = Chosen::find_in(&copy.profile, None, &copy.state).unwrap();
    let build = ReleaseTag::parse_version(VERSION).unwrap();
    // The optional activation receipt cannot be written either.
    hooks::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let result = prepare_in(&copy.profile, chosen, &build, |path| {
        if path.ends_with("EVB Viewer") {
            Ok(0)
        } else {
            plenty(path)
        }
    });
    hooks::clear();
    let prepared = result.unwrap();
    assert_eq!(prepared.root, copy.root);
    assert!(prepared.activation.is_none());
    assert!(prepared.refused.is_empty());
    assert_eq!(copy.files(), before);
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
        let chosen = Chosen::find_in(&copy.profile, None, &copy.state).unwrap();
        let result = prepare_in(&copy.profile, chosen, &build, free);
        assert_eq!(result.err().unwrap().kind(), kind);
        assert!(!copy.record.exists());
        assert!(!copy.state.exists());
    }
}

#[cfg(unix)]
#[test]
fn a_profile_behind_a_link_opens_the_store_that_holds_the_work() {
    let (mut copy, spelled) = Copy::behind_a_link();
    let start = |copy: &Copy| copy.prepare(Some(spelled.clone())).unwrap().root;
    let resolved = copy.root.clone();
    let electron = resolve(&spelled, &copy.state).unwrap();
    assert_ne!(resolved, electron);
    let notices = |root: &Path| {
        let strings = crate::shell::catalog::Strings::new(0);
        left_out::untold(root).notices(root, &strings)
    };
    let used = |document: &Path, hour: u64| {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + hour * 3600);
        for path in [document.join("manifest.json"), document.to_owned()] {
            fs::File::open(path).unwrap().set_modified(at).unwrap();
        }
    };
    // Nothing anywhere: the name both apps share.
    assert_eq!(start(&copy), electron);
    // Only an earlier native build left work.
    let old = copy.document("old");
    assert_eq!(start(&copy), resolved);
    assert!(notices(&resolved).is_empty());
    // Both hold work: the newer one opens, and the other is named once.
    copy.root = electron.clone();
    let new = copy.document("new");
    used(&old, 1);
    used(&new, 2);
    let before = fs::read(old.join("r2.pdf")).unwrap();
    assert_eq!(start(&copy), electron);
    let told = notices(&electron);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(resolved.to_str().unwrap()), "{told:?}");
    left_out::untold(&electron).told(&electron).unwrap();
    assert_eq!(start(&copy), electron);
    assert!(notices(&electron).is_empty());
    assert_eq!(fs::read(old.join("r2.pdf")).unwrap(), before);
    used(&old, 3);
    assert_eq!(start(&copy), resolved);
    assert!(notices(&resolved)[0].contains(electron.to_str().unwrap()));
    assert!(new.join("manifest.json").exists());
    // One that cannot be examined is named too, and stops nothing.
    let marker = resolved.parent().unwrap().join(OWNER);
    fs::write(&marker, br#"{"namespace":"other","userDataPath":"/"}"#).unwrap();
    fs::remove_dir_all(electron.join("left-out")).unwrap();
    assert_eq!(start(&copy), electron);
    assert_eq!(notices(&electron).len(), 1);
}

#[cfg(unix)]
#[test]
fn a_store_that_holds_only_window_records_is_not_left_out() {
    let (mut copy, spelled) = Copy::behind_a_link();
    let start = |copy: &Copy| copy.prepare(Some(spelled.clone())).unwrap().root;
    let resolved = copy.root.clone();
    let electron = resolve(&spelled, &copy.state).unwrap();
    let windows = resolved.join("workspaces");
    // A window without a document, and a write that a crash cut short, are no work.
    copy.window("empty", &[]);
    fs::write(windows.join("cut.json.1.tmp"), b"{").unwrap();
    assert_eq!(start(&copy), electron);
    // A PDF nobody edited has no document directory: only the window names it.
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(windows.join("empty.json")).unwrap()).unwrap();
    record["layout"]["checkpoint"]["tabs"] =
        json!([{"tabId": "tab", "fileName": "same.pdf", "sourceRef": "/same.pdf"}]);
    fs::write(windows.join("clean.json"), record.to_string()).unwrap();
    assert_eq!(start(&copy), resolved);
    // The other name holds work too: one opens, and the other is named.
    copy.root = electron.clone();
    copy.window("shown", &["gone"]);
    let root = start(&copy);
    let strings = crate::shell::catalog::Strings::new(0);
    let notices = left_out::untold(&root).notices(&root, &strings);
    assert_eq!(notices.len(), 1, "{notices:?}");
    // One that cannot be read is kept as evidence, so its store is found as well.
    fs::remove_dir_all(electron).unwrap();
    fs::write(windows.join("clean.json"), b"damaged").unwrap();
    assert_eq!(start(&copy), resolved);
}

#[cfg(unix)]
fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Starts, expects the store `opened`, and returns whether the start names `left`, and only that.
#[cfg(unix)]
fn opens_and_names(copy: &Copy, spelled: &Path, opened: &Path, left: &Path) -> bool {
    let root = copy.prepare(Some(spelled.to_owned())).unwrap().root;
    assert_eq!(root, opened);
    let untold = left_out::untold(&root);
    let notices = untold.notices(&root, &crate::shell::catalog::Strings::new(0));
    untold.told(&root).unwrap();
    match &notices[..] {
        [] => false,
        [notice] => {
            let place = format!("\u{2068}{}\u{2069}", left.display());
            assert!(notice.contains(&place), "{notice}");
            true
        }
        _ => panic!("{notices:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_store_whose_folder_or_owner_record_is_refused_does_not_stop_the_start() {
    let (mut copy, spelled) = Copy::behind_a_link();
    let resolved = copy.root.clone();
    copy.document("old");
    let electron = resolve(&spelled, &copy.state).unwrap();
    copy.root = electron.clone();
    copy.document("new");
    let folder = electron.parent().unwrap();
    let marker = folder.join(OWNER);
    let label = folder.file_name().unwrap().to_str().unwrap();
    let owner = json!({"namespace": label.strip_prefix("evb-viewer-").unwrap(),
        "userDataPath": spelled.to_str().unwrap()});
    fs::write(&marker, owner.to_string()).unwrap();
    mode(&marker, 0o000);
    if fs::read(&marker).is_ok() {
        return; // Root reads everything.
    }
    mode(&marker, 0o600);
    let before = copy.files();
    let start = || copy.prepare(Some(spelled.clone())).unwrap().root;
    let named = || opens_and_names(&copy, &spelled, &resolved, &electron);
    // The last one can be entered, and its folders be read, but not be listed.
    for (place, refused, open) in [
        (folder, 0o000, 0o700),
        (&marker, 0o000, 0o600),
        (&electron, 0o311, 0o700),
    ] {
        assert_eq!(start(), electron);
        mode(place, refused);
        assert!(named() && named(), "{place:?}");
        mode(place, open);
        assert_eq!(copy.files(), before);
    }
    // Without any other work the app starts as well.
    fs::remove_dir_all(resolved.parent().unwrap()).unwrap();
    mode(folder, 0o000);
    assert!(named() && named());
    mode(folder, 0o700);
    assert_eq!(start(), electron);
    assert_eq!(copy.files(), before);
}

#[cfg(unix)]
#[test]
fn a_second_store_that_an_earlier_start_set_aside_is_named_by_its_own_place() {
    let (mut copy, spelled) = Copy::behind_a_link();
    let resolved = copy.root.clone();
    let electron = resolve(&spelled, &copy.state).unwrap();
    copy.root = electron.clone();
    copy.document("new");
    mode(&electron, 0o000);
    if fs::read_dir(&electron).is_ok() {
        return; // Root reads everything.
    }
    let start = |copy: &Copy| copy.prepare(Some(spelled.clone())).unwrap().root;
    assert_eq!(start(&copy), electron);
    let aside = left_out::stores_aside(&electron).unwrap().remove(0);
    copy.root = resolved.clone();
    let newer = copy.document("newer").join("manifest.json");
    let later = SystemTime::now() + Duration::from_secs(3600);
    fs::File::open(newer).unwrap().set_modified(later).unwrap();
    let named = || opens_and_names(&copy, &spelled, &resolved, &aside);
    // First with the empty store that took its place, then without one.
    assert!(named());
    fs::remove_dir_all(&electron).unwrap();
    assert!(named());
    mode(&aside, 0o755);
    assert!(named() && !named());
    assert!(aside.join("documents/new/manifest.json").exists());
}

#[cfg(unix)]
#[test]
fn of_two_stores_the_one_that_cannot_be_read_does_not_stop_the_start() {
    let (mut copy, spelled) = Copy::behind_a_link();
    let start = |copy: &Copy| copy.prepare(Some(spelled.clone())).unwrap().root;
    let resolved = copy.root.clone();
    let old = copy.document("old");
    let electron = resolve(&spelled, &copy.state).unwrap();
    copy.root = electron.clone();
    copy.document("new");
    mode(&electron, 0o000);
    if fs::read_dir(&electron).is_ok() {
        mode(&electron, 0o755);
        return; // Root reads everything.
    }
    let strings = crate::shell::catalog::Strings::new(0);
    let named = || opens_and_names(&copy, &spelled, &resolved, &electron);
    // The other one opens, and this one is named at every start.
    assert!(named() && named());
    // Its work is newer than the last start could know: it opens as soon as it can be read.
    mode(&electron, 0o755);
    let before = copy.files();
    assert!(
        before
            .keys()
            .any(|file| file.ends_with("new/manifest.json"))
    );
    assert_eq!(start(&copy), electron);
    // With newer work in the other one, it is named once more.
    mode(&electron, 0o000);
    assert!(named());
    mode(&electron, 0o755);
    let later = SystemTime::now() + Duration::from_secs(3600);
    fs::File::open(old.join("manifest.json"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(named() && !named());
    assert_eq!(copy.files(), before);
    mode(&electron, 0o000);
    // The only store with work was set aside. Its work still counts beside older work.
    let hidden = copy.base.join("hidden");
    fs::rename(&resolved, &hidden).unwrap();
    assert_eq!(start(&copy), electron);
    fs::rename(&hidden, &resolved).unwrap();
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for path in [old.join("manifest.json"), old] {
        fs::File::open(path)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
    }
    assert_eq!(start(&copy), electron);
    let notices = left_out::untold(&electron).notices(&electron, &strings);
    assert_eq!(notices.len(), 2, "{notices:?}");
    for aside in left_out::stores_aside(&electron).unwrap() {
        mode(&aside, 0o755);
    }
}

#[cfg(unix)]
#[test]
fn a_changed_profile_link_does_not_open_a_store_twice() {
    use std::os::unix::fs::symlink;
    let (mut copy, spelled) = Copy::behind_a_link();
    let running = copy.prepare(Some(spelled.clone())).unwrap();
    // The user moves the profile while the app runs.
    let moved = copy.base.join("moved");
    fs::create_dir(&moved).unwrap();
    fs::remove_file(&spelled).unwrap();
    symlink(&moved, &spelled).unwrap();
    copy.profile = moved;
    let refused = copy.prepare(Some(spelled.clone())).err().unwrap();
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    let root = running.root.clone();
    drop(running);
    assert_eq!(copy.prepare(Some(spelled)).unwrap().root, root);
}

#[test]
fn a_damaged_working_copy_is_left_alone_while_the_others_open() {
    let copy = Copy::new();
    let first = copy.document("left");
    let second = copy.document("right");
    let bytes = fs::read(first.join("r2.pdf")).unwrap();
    let bad = second.join("r2.pdf");
    fs::write(&bad, b"wrong bytes").unwrap();
    copy.refuses_only("right");
    fs::write(&bad, b"short").unwrap();
    copy.refuses_only("right");
    fs::write(&bad, b"first bytes").unwrap();
    let unknown = second.join("future-media.json");
    fs::write(&unknown, b"please keep").unwrap();
    copy.refuses_only("right");
    assert_eq!(fs::read(&unknown).unwrap(), b"please keep");
    fs::remove_file(unknown).unwrap();
    assert_eq!(fs::read(first.join("r2.pdf")).unwrap(), bytes);
    let activation = copy.open().unwrap().unwrap();
    assert_eq!(activation.receipt.documents_checked, 2);
    assert_eq!(fs::read(first.join("r2.pdf")).unwrap(), bytes);
    activation.ready(2).unwrap();
    assert!(copy.open().unwrap().is_none());
    // Even a complete receipt never skips later preflight.
    fs::remove_file(&bad).unwrap();
    copy.refuses_only("right");
}

#[test]
fn an_interrupted_create_or_a_changed_source_does_not_stop_the_start() {
    let copy = Copy::new();
    copy.document("book");
    // The first revision is durable before the first manifest.
    let created = copy.root.join("documents/created");
    fs::create_dir(&created).unwrap();
    fs::write(created.join("r1.pdf"), b"new bytes").unwrap();
    // Nothing tells it from work whose manifest is not there yet, so it stays.
    copy.refuses_only("created");
    let copy = Copy::new();
    copy.document("book");
    // Drafts on a PDF another program has rewritten since.
    let source = copy.base.join("source.pdf");
    fs::write(&source, b"%PDF-1.4\n").unwrap();
    let changed = copy.root.join("documents/changed");
    fs::create_dir(&changed).unwrap();
    let mut manifest = Manifest::new("pdf".into(), Some("source.pdf".into()));
    manifest.destination = Some(source.to_string_lossy().into());
    manifest.baseline = witness::file_witness(&source, false).unwrap();
    manifest.drafts = Some("drafts-abc.json".into());
    fs::write(
        changed.join("manifest.json"),
        manifest::encode_bytes(&manifest),
    )
    .unwrap();
    fs::write(changed.join("drafts-abc.json"), b"{}").unwrap();
    fs::write(&source, b"%PDF-1.4\nrewritten elsewhere\n").unwrap();
    copy.accepts_unchanged("changed");
    // Without the PDF there is nothing to show the drafts on.
    fs::remove_file(&source).unwrap();
    copy.refuses_only("changed");
}

/// What the store knows of the bytes a PDF had when its draft was made.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Known {
    Nothing,
    /// In the baseline, beside the numbers.
    Baseline,
    /// Described because no copy could be kept.
    Opened,
    /// The first revision's own bytes.
    Copy,
}

/// A store with a draft without a working copy. Its PDF, `source.pdf`, has other numbers than the store
/// wrote down: those that `changed` names.
fn draft_on_a_renumbered_pdf(known: Known, changed: &[&str]) -> (Copy, PathBuf, PathBuf) {
    let copy = Copy::new();
    let source = copy.base.join("source.pdf");
    let bytes = b"%PDF-1.4\n";
    fs::write(&source, bytes).unwrap();
    let mut parts: Vec<String> = witness::path_fact(&source)
        .unwrap()
        .unwrap()
        .split(':')
        .map(str::to_owned)
        .collect();
    for (index, name) in [(1, "size"), (2, "time"), (3, "device"), (4, "id")] {
        if changed.contains(&name) {
            parts[index].push('1');
        }
    }
    let content = witness::content_of_path(&source, bytes.len() as u64).unwrap();
    let mut baseline = parts.join(":");
    if known == Known::Baseline {
        baseline = format!("{baseline} {content}");
    }
    let dir = copy.root.join("documents/moved");
    fs::create_dir_all(&dir).unwrap();
    let mut manifest = Manifest::new("pdf".into(), Some("source.pdf".into()));
    manifest.destination = Some(source.to_string_lossy().into());
    if known == Known::Opened {
        manifest.describe_opened(&content, None, None);
    }
    if known == Known::Copy {
        fs::write(dir.join("r1.pdf"), bytes).unwrap();
        let mut first = Revision::new(1, "r1.pdf".into(), bytes.len() as u64);
        first.witness = Some(baseline.clone());
        manifest
            .history
            .push(manifest::HistoryRevision::File(first));
    }
    manifest.baseline = Some(baseline);
    manifest.drafts = Some("drafts-abc.json".into());
    fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
    // As the predecessor writes a changed opening page.
    let drafts = json!({"annotationRecovery": {
        "artifactId": "document-drafts",
        "documentInstanceId": "session",
        "workingCopyRef": dir.join("document.pdf"),
        "workingByteRevision": "1",
        "annotationMutationGeneration": 0,
        "payload": {
            "version": 3,
            "annotationReadRevision": null,
            "annotationMutationGeneration": 0,
            "changedFields": {},
            "entities": [],
            "drafts": [],
            "metadata": {"openingPage": {"revision": 1, "dirty": true, "page": 3}},
        },
    }});
    fs::write(dir.join("drafts-abc.json"), drafts.to_string()).unwrap();
    (copy, source, dir)
}

/// Other bytes of the same length and time, as an outside program can write them.
fn replace_bytes(path: &Path) {
    let modified = path.metadata().unwrap().modified().unwrap();
    let mut bytes = fs::read(path).unwrap();
    *bytes.last_mut().unwrap() = b'!';
    fs::write(path, bytes).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

fn files_in(dir: &Path) -> Vec<(Vec<u8>, String)> {
    let mut names = fsio::list(dir).unwrap();
    names.sort();
    names
        .into_iter()
        .map(|name| (fs::read(dir.join(&name)).unwrap(), name))
        .collect()
}

fn baseline_in(dir: &Path) -> Option<String> {
    let bytes = fs::read(dir.join("manifest.json")).unwrap();
    manifest::decode_bytes(&bytes).unwrap().baseline
}

/// The start accepts the store, and the draft comes back. Tells whether its file counts as changed.
fn recover_draft(copy: &Copy, source: &Path) -> bool {
    let refused = copy.refused_without_comparing();
    assert!(refused.is_empty(), "{refused:?}");
    let store = Store {
        root: copy.root.clone(),
        refused: refused.into(),
        owner: None,
    };
    let directory = DocumentDirectory::open(&store, "moved").unwrap();
    let (edits, _) =
        crate::pilot_edit::PilotEdit::recover(source.into(), &store, directory, "tab", |_| None)
            .unwrap();
    assert!(edits.dirty());
    edits.changed_since_crash()
}

/// The start accepts the store, but the draft is not shown on the PDF found there. Neither changes.
fn draft_stays_stored(copy: &Copy, source: &Path, case: &str) {
    let dir = copy.root.join("documents/moved");
    let before = (files_in(&dir), fs::read(source).unwrap());
    let refused = copy.refused_without_comparing();
    assert!(refused.is_empty(), "{case}: {refused:?}");
    let store = Store {
        root: copy.root.clone(),
        refused: refused.into(),
        owner: None,
    };
    let page = |index| {
        (index < 5).then_some(crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        })
    };
    let directory = DocumentDirectory::open(&store, "moved").unwrap();
    let recovered =
        crate::pilot_edit::PilotEdit::recover(source.into(), &store, directory, "tab", page);
    assert_eq!(
        recovered.map(|_| ()),
        Err(crate::pilot_edit::Unrecovered::OtherPages),
        "{case}"
    );
    assert_eq!(
        (files_in(&dir), fs::read(source).unwrap()),
        before,
        "{case}"
    );
}

const KNOWN: [Known; 3] = [Known::Baseline, Known::Opened, Known::Copy];

/// A backup, a sync program or a move to another computer keeps the bytes of a PDF, but not always its
/// time, device and file id. Where the bytes are known, they alone decide.
#[test]
fn a_draft_comes_back_on_a_pdf_with_its_known_bytes_whatever_its_numbers() {
    for known in KNOWN {
        for changed in [
            &["device"][..],
            &["id"],
            &["time"],
            &["time", "device", "id"],
        ] {
            let case = format!("{known:?}, other {changed:?}");
            let (copy, source, dir) = draft_on_a_renumbered_pdf(known, changed);
            assert!(!recover_draft(&copy, &source), "{case}");
            // The next Save compares the PDF with this.
            let fact = witness::path_fact(&source).unwrap();
            let baseline = baseline_in(&dir).unwrap();
            assert_eq!(baseline.split(' ').next(), fact.as_deref(), "{case}");
            let content = witness::content_fact(&baseline);
            assert_eq!(content.is_some(), known == Known::Baseline, "{case}");
        }
    }
}

/// The start does not know whether the PDF still fits, so it neither accepts the draft nor changes it. The
/// draft comes back with the PDF.
#[test]
fn a_draft_waits_in_the_store_while_its_pdf_cannot_be_read() {
    for known in [Known::Nothing, Known::Baseline, Known::Opened, Known::Copy] {
        for changed in [&["device"][..], &["time"]] {
            // Without known bytes another time leaves nothing to come back on.
            if known == Known::Nothing && changed == ["time"] {
                continue;
            }
            let (copy, source, dir) = draft_on_a_renumbered_pdf(known, changed);
            let case = format!("{known:?}, other {changed:?}");
            let before = files_in(&dir);
            // A drive that is not there.
            let away = copy.base.join("away.pdf");
            fs::rename(&source, &away).unwrap();
            for _ in 0..2 {
                copy.refuses_only("moved");
            }
            fs::rename(&away, &source).unwrap();
            #[cfg(unix)]
            {
                mode(&source, 0o000);
                // Root reads everything.
                if fs::File::open(&source).is_err() {
                    copy.refuses_only("moved");
                }
                mode(&source, 0o600);
            }
            assert_eq!(files_in(&dir), before, "{case}");
            let is_unproven = known == Known::Nothing;
            assert_eq!(recover_draft(&copy, &source), is_unproven, "{case}");
        }
    }
}

/// Another PDF can have the same size and time. The start accepts the draft, and recovery finds nothing
/// that says its pages are the ones the draft names.
#[test]
fn a_draft_stays_in_the_store_when_the_pdf_has_other_bytes_of_the_same_size_and_time() {
    for known in KNOWN {
        let (copy, source, _) = draft_on_a_renumbered_pdf(known, &["device", "id"]);
        replace_bytes(&source);
        draft_stays_stored(&copy, &source, &format!("{known:?}"));
    }
}

/// Without known bytes an equal size and time bring the draft back, but nobody has compared the PDF. The
/// store does not take it for the opened one, so a plain Save finds a conflict, also after another start.
#[test]
fn a_draft_on_a_pdf_nobody_compared_is_shown_and_never_saved_over_it() {
    for changed in [&["device"][..], &["id"], &["device", "id"]] {
        let case = format!("other {changed:?}");
        let (copy, source, dir) = draft_on_a_renumbered_pdf(Known::Nothing, changed);
        let (before, baseline) = (fs::read(&source).unwrap(), baseline_in(&dir));
        for _ in 0..2 {
            assert!(recover_draft(&copy, &source), "{case}");
            assert_eq!(baseline_in(&dir), baseline, "{case}");
        }
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut directory = DocumentDirectory::open(&store, "moved").unwrap();
        let saved = directory
            .save(SaveOptions {
                byte_revision: Some(directory.state().byte_revision),
                commit: Some(Mutation::new(Change::Rewrite {
                    source: Source::Bytes(b"%PDF-1.4\nwith the draft\n"),
                    imported: false,
                    open_only: false,
                    destination: None,
                })),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(
            matches!(saved, SaveResult::Conflict { .. }),
            "{case}: {saved:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), before, "{case}");
    }
    for changed in ["time", "size"] {
        let (copy, source, _) = draft_on_a_renumbered_pdf(Known::Nothing, &[changed]);
        draft_stays_stored(&copy, &source, &format!("other {changed}"));
    }
}

/// The predecessor keeps no content of a PDF it edited. When the PDF has another time, its draft opens on the
/// document's own bytes, never on the PDF found, and a plain Save finds a conflict. Without own bytes the
/// draft stays in the store (`a_draft_on_a_pdf_nobody_compared_is_shown_and_never_saved_over_it`).
#[test]
fn a_draft_with_bytes_of_its_own_opens_on_them_when_the_pdf_has_another_time() {
    let (copy, source, dir) = draft_on_a_renumbered_pdf(Known::Nothing, &["time"]);
    let (before, baseline) = (fs::read(&source).unwrap(), baseline_in(&dir));
    let own = b"%PDF-1.4\nedited\n";
    fs::write(dir.join("r2.pdf"), own).unwrap();
    let path = dir.join("manifest.json");
    let mut manifest = manifest::decode_bytes(&fs::read(&path).unwrap()).unwrap();
    manifest.current = Some(Revision::new(2, "r2.pdf".into(), own.len() as u64));
    manifest.next = 3;
    manifest.history = vec![manifest::HistoryRevision::Destination {
        witness: baseline.clone().unwrap(),
        text_identity: None,
        extra: Default::default(),
    }];
    fs::write(&path, manifest::encode_bytes(&manifest)).unwrap();
    let drafts = dir.join("drafts-abc.json");
    let text = fs::read_to_string(&drafts).unwrap();
    let token = |id| format!(r#""workingByteRevision":"{id}""#);
    assert!(text.contains(&token(1)));
    fs::write(&drafts, text.replace(&token(1), &token(2))).unwrap();

    let (refused, _) = copy.start().unwrap();
    assert!(refused.is_empty(), "{refused:?}");
    let store = Store {
        root: copy.root.clone(),
        refused: refused.into(),
        owner: None,
    };
    let directory = DocumentDirectory::open(&store, "moved").unwrap();
    let (edits, _) =
        crate::pilot_edit::PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None)
            .unwrap();
    assert!(edits.dirty() && !edits.changed_since_crash() && edits.on_earlier_version());
    let shown = edits.working().expect("the views read the own bytes");
    assert_eq!(fs::read(&shown.path).unwrap(), own);
    drop((shown, edits));
    assert_eq!(baseline_in(&dir), baseline);

    let mut directory = DocumentDirectory::open(&store, "moved").unwrap();
    let saved = directory
        .save(SaveOptions {
            expected: Some(2),
            byte_revision: Some(directory.state().byte_revision),
            ..SaveOptions::default()
        })
        .unwrap();
    assert!(matches!(saved, SaveResult::Conflict { .. }), "{saved:?}");
    assert_eq!(fs::read(&source).unwrap(), before);
}

/// A start copied an unsaved Scan Cleanup result and ended before it recorded the copy. The old app's file is
/// gone or has other bytes now. The drafts are on the copy, so the document opens; half a copy is no copy.
#[test]
fn drafts_on_the_copy_of_a_takeover_open_without_the_old_file() {
    for (now, whole) in [("gone", true), ("changed", true), ("gone", false)] {
        let copy = Copy::new();
        let source = copy.base.join("Book-clean.pdf");
        fs::write(&source, b"%PDF-1.4\n").unwrap();
        let dir = copy.root.join("documents/taken");
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = Manifest::new("pdf".into(), Some("Book-clean.pdf".into()));
        manifest.destination = Some(source.to_string_lossy().into());
        manifest.baseline = witness::file_witness(&source, false).unwrap();
        manifest.drafts = Some("drafts-abc.json".into());
        fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
        let drafts = json!({"annotationRecovery": {
            "artifactId": "document-drafts",
            "documentInstanceId": "session",
            "workingCopyRef": dir.join("document.pdf"),
            "workingByteRevision": "1",
            "annotationMutationGeneration": 0,
            "payload": {
                "version": 3,
                "annotationReadRevision": null,
                "annotationMutationGeneration": 0,
                "changedFields": {},
                "entities": [],
                "drafts": [],
                "metadata": {"openingPage": {"revision": 1, "dirty": true, "page": 3}},
            },
        }});
        fs::write(dir.join("drafts-abc.json"), drafts.to_string()).unwrap();
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut commits = 0;
        hooks::on("commit", move || {
            commits += 1;
            // The note is on the disk, the document that uses the copy is not.
            if commits == 1 {
                return Ok(());
            }
            Err(io::Error::other("the disk is full"))
        });
        let mut document = DocumentDirectory::open(&store, "taken").unwrap();
        assert!(document.leave_destination().is_err());
        hooks::clear();
        drop(document);
        assert_eq!(fs::read(dir.join("r1.pdf")).unwrap(), b"%PDF-1.4\n");
        if now == "gone" {
            fs::remove_file(&source).unwrap();
        } else {
            fs::write(&source, b"%PDF-1.4\nanother one\n").unwrap();
        }
        if !whole {
            fs::write(dir.join("r1.pdf"), b"%PDF").unwrap();
            copy.refuses_only("taken");
            continue;
        }
        copy.open().unwrap();
        let mut document = DocumentDirectory::open(&store, "taken").unwrap();
        document.leave_destination().unwrap();
        assert!(document.drafts().unwrap().is_some(), "{now}");
        assert_eq!(document.read(0, 9).unwrap(), b"%PDF-1.4\n", "{now}");
    }
}

/// The predecessor keeps the path as the user opened it, for example through a Documents folder that was
/// moved and left a link behind.
#[cfg(unix)]
#[test]
fn a_document_opened_through_a_linked_folder_opens_and_saves_to_the_real_one() {
    for (case, resolves) in [
        ("same", true),
        ("known", true),
        ("changed", false),
        ("same size and time", false),
        ("gone", false),
    ] {
        let copy = Copy::new();
        let real = copy.base.join("moved");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("same.pdf"), b"%PDF-1.4\n").unwrap();
        let link = copy.base.join("Documents");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let opened = link.join("same.pdf");
        let dir = copy.document("book");
        let path = dir.join("manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&path).unwrap()).unwrap();
        manifest.destination = Some(opened.to_string_lossy().into());
        manifest.baseline = witness::file_witness(&opened, false).unwrap();
        assert!(manifest.baseline.is_some());
        // What this app adds: the content of the opening, which the baseline does not name.
        let content = match case {
            "known" => Some(b"%PDF-1.4\n"),
            "same size and time" => Some(b"%PDF-1.5\n"),
            _ => None,
        };
        if let Some(content) = content {
            let was = copy.base.join("was.pdf");
            fs::write(&was, content).unwrap();
            let content = witness::content_of_path(&was, content.len() as u64).unwrap();
            manifest
                .extra
                .insert("evbOpenedContent".into(), content.into());
        }
        fs::write(&path, manifest::encode_bytes(&manifest)).unwrap();
        match case {
            "changed" => fs::write(real.join("same.pdf"), b"%PDF-1.4\nother\n").unwrap(),
            "gone" => fs::remove_dir_all(&real).unwrap(),
            _ => {}
        }
        let (refused, _) = copy.start().unwrap();
        assert!(refused.is_empty(), "{case}: {refused:?}");
        let store = Store {
            root: copy.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let document = DocumentDirectory::open(&store, "book").unwrap();
        let expected = if resolves {
            fsio::resolve_destination(&opened).unwrap()
        } else {
            opened
        };
        assert_eq!(
            document.state().destination.map(PathBuf::from),
            Some(expected),
            "{case}"
        );
    }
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
fn unresolved_references_and_unknown_drafts_are_never_consumed() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let original = dir.join("manifest.json");
    let mut manifest = manifest::decode_bytes(&fs::read(&original).unwrap()).unwrap();
    manifest.drafts = Some("drafts-abc.json".into());
    fs::write(&original, manifest::encode_bytes(&manifest)).unwrap();
    copy.refuses_only("book");
    let drafts = dir.join("drafts-abc.json");
    fs::write(
        &drafts,
        br#"{"annotationRecovery":{"payload":{"future":2}}}"#,
    )
    .unwrap();
    copy.refuses_only("book");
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
    copy.refuses_only("book");
    assert_eq!(fs::read(&witness).unwrap(), b"owner bytes");
}

/// Settling would remove the staging file and rename what lies hidden beside it.
#[test]
fn an_interrupted_save_to_a_name_with_half_a_character_touches_nothing_beside_it() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let files = copy.base.join("files");
    fs::create_dir(&files).unwrap();
    let neighbour = files.join("half \u{fffd}.pdf");
    let temp = files.join(".0123456789abcdef.tmp");
    let displaced = crate::store::publication::displaced_path(&neighbour);
    for path in [&neighbour, &temp, &displaced] {
        fs::write(path, path.to_str().unwrap()).unwrap();
    }
    let original = dir.join("manifest.json");
    let sound = fs::read(&original).unwrap();
    let publish = manifest::PendingPublish {
        destination: neighbour.to_string_lossy().into_owned(),
        temp: Some(temp.to_string_lossy().into_owned()),
        ..Default::default()
    };
    // Of a Save, of a Save As, and of one that an earlier start could not settle.
    for (own, late) in [(true, false), (false, false), (false, true)] {
        let mut manifest = manifest::decode_bytes(&sound).unwrap();
        if own {
            manifest.destination = Some(publish.destination.clone());
        }
        if late {
            manifest.unsettled = Some(vec![publish.clone()]);
        } else {
            manifest.pending_publish = Some(publish.clone());
        }
        let text = String::from_utf8(manifest::encode_bytes(&manifest)).unwrap();
        fs::write(&original, text.replace('\u{fffd}', r"\ud83d")).unwrap();
        assert!(copy.start().unwrap().0.is_empty(), "{own} {late}");
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let document = DocumentDirectory::open(&store, "book").unwrap();
        for path in [&neighbour, &temp, &displaced] {
            let bytes = fs::read(path).ok();
            assert_eq!(bytes.as_deref(), Some(path.to_str().unwrap().as_bytes()));
        }
        assert_eq!(document.state().destination.is_none(), own);
        assert!(document.state().dirty);
        document.remove().unwrap();
        copy.document("book");
    }
    assert_eq!(fsio::list(&files).unwrap().len(), 3);
}

/// A crash between the exchange and its cleanup leaves the version before the Save only in a hidden file.
#[test]
fn a_hidden_file_of_an_interrupted_save_to_an_unknown_place_is_named_once() {
    use crate::store::reach::drills;
    for (folder, hidden, is_silent, named) in [
        (
            "files",
            Some(".half \u{fffd}.pdf.evb-replaced"),
            false,
            true,
        ),
        ("files", Some(".0123456789abcdef.tmp"), false, true),
        ("files", None, false, false),
        // Nothing can tell what is in these. The second one does not hold the start.
        ("half \u{fffd}", None, false, true),
        ("files", None, true, true),
    ] {
        let copy = Copy::new();
        let dir = copy.document("book");
        let files = copy.base.join(folder);
        fs::create_dir(&files).unwrap();
        if let Some(hidden) = hidden {
            fs::write(files.join(hidden), b"the version before the Save").unwrap();
        }
        let path = |name: &str| files.join(name).to_string_lossy().into_owned();
        let original = dir.join("manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&original).unwrap()).unwrap();
        manifest.pending_publish = Some(manifest::PendingPublish {
            destination: path("half \u{fffd}.pdf"),
            temp: Some(path(".0123456789abcdef.tmp")),
            ..Default::default()
        });
        let text = String::from_utf8(manifest::encode_bytes(&manifest)).unwrap();
        fs::write(&original, text.replace('\u{fffd}', r"\ud83d")).unwrap();
        let drive = is_silent.then(|| drills::Dead::new(&files));
        assert!(copy.start().unwrap().0.is_empty());
        drop(drive);
        drills::next_start(&files);
        // Nothing of the document is left when the reader is told.
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let document = DocumentDirectory::open(&store, "book").unwrap();
        document.remove().unwrap();
        let untold = left_out::untold(&copy.root);
        let strings = crate::shell::catalog::Strings::new(0);
        let notices = untold.notices(&copy.root, &strings);
        assert_eq!(notices.len(), usize::from(named), "{folder} {hidden:?}");
        for notice in &notices {
            assert!(notice.contains(files.to_str().unwrap()), "{notice}");
        }
        untold.told(&copy.root).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("r2.pdf"), b"first bytes").unwrap();
        fs::write(&original, text.replace('\u{fffd}', r"\ud83d")).unwrap();
        copy.start().unwrap();
        assert!(left_out::untold(&copy.root).is_empty(), "{folder}");
        if let Some(hidden) = hidden {
            let bytes = fs::read(files.join(hidden)).unwrap();
            assert_eq!(bytes, b"the version before the Save");
        }
    }
}

#[test]
fn a_damaged_signed_record_is_kept_and_its_document_stays_protected() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let destination = copy.base.join("book").join("same.pdf");
    fs::create_dir_all(destination.parent().unwrap()).unwrap();
    fs::write(&destination, b"signed bytes").unwrap();
    let records = copy.root.join("signed-originals");
    fs::create_dir_all(&records).unwrap();
    let damaged: &[u8] = br#"{"version":7}"#;
    fs::write(records.join("book.json"), damaged).unwrap();
    // Nothing opens the document of this one.
    fs::write(records.join("gone.json"), damaged).unwrap();
    assert!(copy.start().unwrap().0.is_empty());
    let protected = signed::read(&copy.root, "book").unwrap();
    assert!(signed::is_same(&destination, &protected));
    assert_eq!(fs::read(records.join("gone.json")).unwrap(), damaged);
    let kept = copy.root.join("left-out/signed-originals");
    let names = fsio::list(&kept).unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(fs::read(kept.join(&names[0])).unwrap(), damaged);
    let untold = left_out::untold(&copy.root);
    let strings = crate::shell::catalog::Strings::new(0);
    let notices = untold.notices(&copy.root, &strings);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(&names[0]), "{notices:?}");
    untold.told(&copy.root).unwrap();
    copy.open().unwrap();
    assert!(left_out::untold(&copy.root).is_empty());
    assert_eq!(fsio::list(&kept).unwrap().len(), 1);
    // Without its original the document cannot be protected, so it is left alone.
    let mut manifest =
        manifest::decode_bytes(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    manifest.destination = None;
    fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
    fs::write(records.join("book.json"), damaged).unwrap();
    copy.refuses_only("book");
    assert_eq!(fs::read(records.join("book.json")).unwrap(), damaged);
}

fn checkpoints(copy: &Copy, refused: BTreeSet<String>) -> Checkpoints {
    Checkpoints::new(Store {
        root: copy.root.clone(),
        refused: refused.into(),
        owner: None,
    })
}

#[test]
fn a_directory_without_a_manifest_is_named_at_every_start_and_never_removed() {
    let copy = Copy::new();
    copy.document("book");
    for id in ["work", "bare"] {
        fs::create_dir(copy.root.join("documents").join(id)).unwrap();
    }
    fs::write(copy.root.join("documents/work/r2.pdf"), b"private bytes").unwrap();
    copy.window("one", &["work", "bare", "book"]);
    let before = copy.files();
    let kept = BTreeSet::from(["bare".to_owned(), "work".to_owned()]);
    assert_eq!(copy.start().unwrap().0, kept);
    let place = copy.root.join("documents").join("work");
    // Only the empty manifest that keeps Electron from it is new.
    let mut marked = before;
    marked.insert(place.join("manifest.json"), Vec::new());
    assert_eq!(copy.files(), marked);
    assert_eq!(start_notices(&copy), [&*place]);
    // The next checkpoint no longer names them, and a later start still leaves them alone.
    copy.window("one", &["book"]);
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, kept);
    checkpoints(&copy, refused).remove_leftovers();
    assert!(place.join("r2.pdf").exists());
    assert!(copy.root.join("documents/bare").is_dir());
    assert_eq!(start_notices(&copy), [&*place]);
    // A damaged list protects every directory that it could have named.
    fs::write(copy.root.join("left-out/left-out.json"), b"{").unwrap();
    assert_eq!(copy.start().unwrap().0, kept);
    let mut untold = left_out::untold(&copy.root);
    assert_eq!(untold.take_unproved(&copy.root), [&*place]);
    // The damaged list itself is named once.
    assert!(!untold.is_empty());
    untold.told(&copy.root).unwrap();
    // One that was moved away is not named, and one that came back is.
    let elsewhere = copy.base.join("elsewhere");
    fs::rename(&place, &elsewhere).unwrap();
    copy.start().unwrap();
    assert!(
        left_out::untold(&copy.root)
            .take_unproved(&copy.root)
            .is_empty()
    );
    fs::rename(&elsewhere, &place).unwrap();
    assert_eq!(copy.start().unwrap().0, kept);
    assert_eq!(start_notices(&copy), [&*place]);
    // The reader can end the notice. The folder stays all the same.
    left_out::settle(&place).unwrap();
    for _ in 0..2 {
        let (refused, _) = copy.start().unwrap();
        assert_eq!(refused, kept);
        assert!(left_out::untold(&copy.root).is_empty());
        checkpoints(&copy, refused).remove_leftovers();
        assert!(place.join("r2.pdf").exists());
    }
}

/// The documents whose notice asks the reader, of a start that then showed all of its notices.
fn start_notices(copy: &Copy) -> Vec<PathBuf> {
    let mut untold = left_out::untold(&copy.root);
    let unproved = untold.take_unproved(&copy.root);
    assert!(untold.is_empty(), "{untold:?}");
    untold.told(&copy.root).unwrap();
    unproved
}

/// A network or synced folder can show the files of a document before their manifest, after the reader
/// closed its window. No start takes the work for clean or removes it, and the first one that finds the
/// manifest again offers it.
#[test]
fn work_whose_manifest_comes_back_later_is_named_until_then_and_offered_after() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let before = copy.files();
    let manifest = dir.join("manifest.json");
    let away = copy.base.join("not-there-yet.json");
    fs::rename(&manifest, &away).unwrap();
    let none = BTreeSet::new();
    let only = BTreeSet::from(["book".to_owned()]);
    for _ in 0..2 {
        let (refused, _) = copy.start().unwrap();
        assert_eq!(refused, only);
        let checkpoints = checkpoints(&copy, refused);
        checkpoints.remove_leftovers();
        assert_eq!(checkpoints.unshown(&none), []);
        let there: BTreeSet<_> = fsio::list(&dir).unwrap().into_iter().collect();
        assert_eq!(there, ["manifest.json", "r2.pdf"].map(str::to_owned).into());
        assert_eq!(start_notices(&copy), [&*dir]);
    }
    // Also after the reader wanted to hear no more of it.
    left_out::settle(&dir).unwrap();
    fs::rename(&away, &manifest).unwrap();
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, none);
    assert!(left_out::untold(&copy.root).is_empty());
    let checkpoints = checkpoints(&copy, refused);
    checkpoints.remove_leftovers();
    let offered = checkpoints.unshown(&none);
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].directory, "book");
    assert_eq!(copy.files(), before);
}

#[test]
fn a_refused_document_is_not_a_leftover() {
    let copy = Copy::new();
    let dir = copy.document("book");
    let mut manifest =
        manifest::decode_bytes(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    manifest.baseline = manifest.current.as_ref().unwrap().witness.clone();
    assert!(!manifest.is_dirty());
    fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
    fs::write(dir.join("later-format.bin"), b"unknown").unwrap();
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, BTreeSet::from(["book".to_owned()]));
    let before = copy.files();
    checkpoints(&copy, refused).remove_leftovers();
    assert_eq!(copy.files(), before);
}

/// The bytes of two documents are only on drives that do not answer: one never tells whether the file is
/// there, the other opens it and never delivers it. Those of the third are in the store, though its drive
/// does not answer either.
#[test]
fn work_on_a_silent_drive_waits_untouched_and_the_other_work_is_offered() {
    use crate::store::reach::drills::{Dead, next_start};
    let copy = Copy::new();
    let ids = ["far", "gone", "here", "near"];
    let file = |id: &str| copy.base.join(id).join("same.pdf");
    for id in ids {
        let dir = copy.document(id);
        fs::create_dir_all(file(id).parent().unwrap()).unwrap();
        fs::write(file(id), b"first bytes").unwrap();
        if ["far", "gone"].contains(&id) {
            let record = dir.join("manifest.json");
            let mut manifest = manifest::decode_bytes(&fs::read(&record).unwrap()).unwrap();
            manifest.current = None;
            fs::write(&record, manifest::encode_bytes(&manifest)).unwrap();
        }
    }
    copy.window("one", &ids);
    let drives = [
        Dead::new(&file("far")),
        Dead::in_reads(&file("gone")),
        Dead::in_reads(&file("here")),
    ];
    let waiting_files = || {
        let mut files = copy.files();
        let is_open = |part: std::path::Component| {
            ["here", "near"]
                .map(std::ffi::OsStr::new)
                .contains(&part.as_os_str())
        };
        files.retain(|path, _| !path.components().any(is_open));
        files
    };
    let before = waiting_files();

    let since = Instant::now();
    let prepared = copy.prepare(None).unwrap();
    // chance-ok: the limit is what is tested, and three drives that never answer cost only one
    assert!(since.elapsed() < Duration::from_secs(20));
    // Nothing says that they are damaged.
    assert!(prepared.refused.is_empty(), "{:?}", prepared.refused);
    assert!(left_out::untold(&copy.root).is_empty());
    let store = Store {
        root: copy.root.clone(),
        refused: prepared.refused.into(),
        owner: None,
    };
    assert_eq!(
        ids.map(|id| store.waits_for_drive(id)),
        [true, true, false, false]
    );
    let checkpoints = Checkpoints::new(store.clone());
    assert_eq!(checkpoints.plan_claim().unwrap().windows.len(), 1);
    checkpoints.remove_leftovers();
    for id in ["far", "gone"] {
        assert!(DocumentDirectory::open(&store, id).is_err());
    }
    for id in ["here", "near"] {
        let document = DocumentDirectory::open(&store, id).unwrap();
        assert!(document.state().dirty && document.lease_current().is_some());
        assert_eq!(document.is_away(), id == "here");
    }
    assert_eq!(waiting_files(), before);

    // The drives answer late. Those who still asked them change nothing.
    for drive in drives {
        drive.answer();
    }
    // chance-ok: nothing tells that a late thread changes nothing; a short pause can only miss it
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(waiting_files(), before);
    assert!(DocumentDirectory::open(&store, "far").is_err());

    for id in ids {
        next_start(&file(id));
    }
    // The first start is over.
    drop(prepared.lock);
    assert!(copy.prepare(None).unwrap().refused.is_empty());
    for id in ids {
        assert!(!store.waits_for_drive(id));
        DocumentDirectory::open(&store, id).unwrap();
    }
}

/// Twenty files whose metadata and open succeed but whose reads block—across a nonstandard mount
/// path and two distinct alias folders—cost only one parallel startup wait rather than twenty
/// serial waits, while a healthy slow file beside them still recovers.
#[test]
fn twenty_files_that_block_on_read_cost_one_wait_and_a_slow_healthy_file_recovers() {
    use crate::store::reach::drills::{Dead, next_start};
    let copy = Copy::new();
    let folders = [
        copy.base.join("data").join("books"),
        copy.base.join("alias-a").join("books"),
        copy.base.join("alias-b").join("books"),
    ];
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
    }

    let mut ids = Vec::new();
    let mut files = Vec::new();
    let mut drives = Vec::new();
    for index in 0..20usize {
        let id = format!("dead-{index:02}");
        let folder = if index < 10 {
            &folders[0]
        } else if index < 15 {
            &folders[1]
        } else {
            &folders[2]
        };
        let path = folder.join(format!("book-{index:02}.pdf"));
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let dir = copy.document(&id);
        let record = dir.join("manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&record).unwrap()).unwrap();
        manifest.destination = Some(path.to_string_lossy().into());
        if index < 16 {
            manifest.current = None;
        } else {
            manifest.pending_publish = Some(manifest::PendingPublish {
                destination: path.to_string_lossy().into(),
                witness: Some("size:9".into()),
                temp: None,
                baseline: None,
                extra: Default::default(),
            });
        }
        fs::write(&record, manifest::encode_bytes(&manifest)).unwrap();
        drives.push(Dead::in_reads(&path));
        ids.push(id);
        files.push(path);
    }

    // One healthy slow file beside them whose recovery also needs its bytes.
    let slow_id = "healthy-slow".to_owned();
    let slow_file = folders[0].join("healthy-slow.pdf");
    fs::write(&slow_file, b"%PDF-1.4 healthy\n").unwrap();
    {
        let dir = copy.document(&slow_id);
        let record = dir.join("manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&record).unwrap()).unwrap();
        manifest.destination = Some(slow_file.to_string_lossy().into());
        manifest.current = None;
        fs::write(&record, manifest::encode_bytes(&manifest)).unwrap();
    }
    let slow_drive = Dead::in_reads(&slow_file);
    let wake_slow = std::thread::spawn(move || {
        // chance-ok: simulates a healthy slow read that finishes well before the 1.5s limit
        std::thread::sleep(Duration::from_millis(300));
        slow_drive.answer();
    });

    let all_ids: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(slow_id.as_str()))
        .collect();
    copy.window("one", &all_ids);

    let since = Instant::now();
    let prepared = copy.prepare(None).unwrap();
    let elapsed = since.elapsed();
    wake_slow.join().unwrap();

    // chance-ok: twenty blocking-read files must share one 1.5s parallel wait rather than twenty serial waits (~30s)
    assert!(
        elapsed < Duration::from_secs(10),
        "twenty blocking-read files should cost one parallel wait, took {elapsed:?}"
    );
    assert!(prepared.refused.is_empty(), "{:?}", prepared.refused);

    let store = Store {
        root: copy.root.clone(),
        refused: prepared.refused.into(),
        owner: None,
    };
    for (index, id) in ids.iter().enumerate() {
        assert!(
            crate::store::reach::is_known_silent(&files[index]),
            "blocking-read file {id} must be marked silent in the initial parallel batch"
        );
        if index < 16 {
            assert!(store.waits_for_drive(id));
        }
    }
    assert!(
        !crate::store::reach::is_known_silent(&slow_file),
        "healthy slow file beside dead reads must not be marked silent"
    );
    assert!(!store.waits_for_drive(&slow_id));
    let slow_doc = DocumentDirectory::open(&store, &slow_id).unwrap();
    assert!(!slow_doc.is_away());

    for drive in drives {
        drive.answer();
    }
    for file in files.iter().chain(std::iter::once(&slow_file)) {
        next_start(file);
    }
    drop(prepared.lock);
}

#[test]
fn an_unreadable_window_record_is_set_aside_and_the_others_open() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("good", &["book"]);
    fs::create_dir(copy.root.join("documents/loose")).unwrap();
    let torn: &[u8] = b"{ torn";
    let later: &[u8] = br#"{"version":1,"tabs":{},"layout":{"checkpoint":{"version":9}}}"#;
    fs::write(copy.root.join("workspaces/torn.json"), torn).unwrap();
    fs::write(copy.root.join("workspaces/later.json"), later).unwrap();
    // A record that cannot be read may have named this directory.
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, BTreeSet::from(["loose".to_owned()]));
    let found = checkpoints(&copy, refused).read_all().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "good");
    let aside = || {
        let dir = copy.root.join("left-out");
        fsio::list(&dir)
            .unwrap()
            .into_iter()
            .filter(|name| name != "left-out.json")
            .map(|name| fs::read(dir.join(name)).unwrap())
            .collect::<BTreeSet<_>>()
    };
    let kept = BTreeSet::from([torn.to_vec(), later.to_vec()]);
    assert_eq!(aside(), kept);
    let untold = left_out::untold(&copy.root);
    let strings = crate::shell::catalog::Strings::new(0);
    assert_eq!(untold.notices(&copy.root, &strings).len(), 2);
    untold.told(&copy.root).unwrap();
    copy.start().unwrap();
    assert!(left_out::untold(&copy.root).is_empty());
    assert_eq!(aside(), kept);
}

#[test]
fn a_window_naming_a_directory_that_is_gone_carries_the_rest_over() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["gone", "book"]);
    copy.window("two", &["gone"]);
    let before = copy.files();
    copy.open().unwrap().unwrap().ready(1).unwrap();
    let receipt: Receipt = serde_json::from_slice(&fs::read(&copy.record).unwrap()).unwrap();
    assert_eq!(receipt.documents_checked, 1);
    assert_eq!(copy.files(), before);
    let found = checkpoints(&copy, BTreeSet::new()).read_all().unwrap();
    assert_eq!(found.len(), 2);
    let first = found[0].1.as_ref().unwrap().as_ref().unwrap();
    assert!(first.directories.values().any(|id| id == "book"));
}

#[test]
fn an_unusable_activation_record_is_set_aside_and_never_stops_a_start() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    let folder = copy.record.parent().unwrap();
    fs::create_dir_all(folder).unwrap();
    let aside = || {
        let mut kept = Vec::new();
        for name in fsio::list(folder).unwrap() {
            if name.ends_with(".corrupt") {
                kept.push(folder.join(name));
            }
        }
        kept
    };
    for damaged in [&b""[..], b"\0\0\0\0", br#"{"schema":9}"#] {
        fs::write(&copy.record, damaged).unwrap();
        copy.open().unwrap().unwrap().ready(1).unwrap();
        let receipt: Receipt = serde_json::from_slice(&fs::read(&copy.record).unwrap()).unwrap();
        assert_eq!(receipt.restored_documents, Some(1));
        let kept = aside();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(&kept[0]).unwrap(), damaged);
        fs::remove_file(&kept[0]).unwrap();
    }
    fs::remove_file(&copy.record).unwrap();
    fs::create_dir(&copy.record).unwrap();
    copy.open().unwrap().unwrap().ready(1).unwrap();
    assert!(copy.record.is_file() && aside()[0].is_dir());
}

#[cfg(unix)]
#[test]
fn a_linked_or_unreadable_activation_record_never_stops_a_start() {
    use std::os::unix::fs::symlink;
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    let folder = copy.record.parent().unwrap().to_owned();
    let restored = || {
        let receipt: Receipt = serde_json::from_slice(&fs::read(&copy.record).unwrap()).unwrap();
        receipt.restored_documents
    };
    copy.open().unwrap().unwrap().ready(1).unwrap();
    // A link to a good receipt is not followed either, and its target stays as it is.
    let other = copy.base.join("other.json");
    fs::rename(&copy.record, &other).unwrap();
    let before = fs::read(&other).unwrap();
    symlink(&other, &copy.record).unwrap();
    copy.open().unwrap().unwrap().ready(7).unwrap();
    assert_eq!(restored(), Some(7));
    assert!(copy.record.symlink_metadata().unwrap().is_file());
    assert_eq!(fs::read(&other).unwrap(), before);

    mode(&copy.record, 0);
    copy.open().unwrap().unwrap().ready(8).unwrap();
    assert_eq!(restored(), Some(8));

    // Where none can be written, the start goes on without one and changes nothing there.
    mode(&folder, 0o500);
    fs::write(&copy.record, b"damaged").unwrap();
    let left = copy.open();
    mode(&folder, 0o700);
    assert!(left.unwrap().is_none());
    assert_eq!(fs::read(&copy.record).unwrap(), b"damaged");
    let elsewhere = copy.base.join("elsewhere");
    fs::rename(&folder, &elsewhere).unwrap();
    symlink(&elsewhere, &folder).unwrap();
    let names = fsio::list(&elsewhere).unwrap();
    assert!(copy.open().unwrap().is_none());
    assert_eq!(fsio::list(&elsewhere).unwrap(), names);
    assert_eq!(fs::read(&copy.record).unwrap(), b"damaged");
    assert!(folder.symlink_metadata().unwrap().is_symlink());
}

#[test]
fn a_foreign_file_in_the_store_is_skipped_and_kept() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    fs::create_dir(copy.root.join("signed-originals")).unwrap();
    for dir in ["workspaces", "signed-originals"] {
        fs::write(copy.root.join(dir).join(".DS_Store"), b"finder").unwrap();
    }
    // One name no document can have, and one that a document could.
    fs::write(copy.root.join("documents/.DS_Store"), b"finder").unwrap();
    fs::write(copy.root.join("documents/desktop"), b"foreign").unwrap();
    let before = copy.files();
    copy.open().unwrap().unwrap().ready(1).unwrap();
    let receipt: Receipt = serde_json::from_slice(&fs::read(&copy.record).unwrap()).unwrap();
    assert_eq!(receipt.documents_checked, 1);
    assert_eq!(copy.files(), before);
    // A folder with such a name can hold work of a later version.
    let strange = copy.root.join("documents").join("not a document");
    fs::create_dir(&strange).unwrap();
    fs::write(strange.join("work"), b"later format").unwrap();
    let before = copy.files();
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, BTreeSet::from(["not a document".to_owned()]));
    checkpoints(&copy, refused).remove_leftovers();
    assert_eq!(copy.files(), before);
    let untold = left_out::untold(&copy.root);
    let strings = crate::shell::catalog::Strings::new(0);
    let notices = untold.notices(&copy.root, &strings);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(strange.to_str().unwrap()));
}

#[cfg(unix)]
#[test]
fn an_unreadable_folder_of_the_store_is_kept_beside_it_and_returns() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let strings = crate::shell::catalog::Strings::new(0);
    for folder in ["documents", "workspaces"] {
        let copy = Copy::new();
        copy.document("book");
        copy.window("one", &["book"]);
        fs::create_dir(copy.root.join("signed-originals")).unwrap();
        fs::create_dir(copy.root.join("documents/loose")).unwrap();
        let before = copy.files();
        let place = copy.root.join(folder);
        mode(&place, 0o000);
        if fs::read_dir(&place).is_ok() {
            mode(&place, 0o755);
            return; // Root reads everything.
        }
        copy.start().unwrap();
        assert!(!place.exists());
        let untold = left_out::untold(&copy.root);
        let notices = untold.notices(&copy.root, &strings);
        assert_eq!(notices.len(), 1, "{notices:?}");
        let aside = fsio::list(&copy.root)
            .unwrap()
            .into_iter()
            .find(|name| name.starts_with(&format!("{folder}.unread-")))
            .unwrap();
        assert!(notices[0].contains(&aside), "{notices:?}");
        let kept = fs::symlink_metadata(copy.root.join(&aside)).unwrap();
        assert_eq!(kept.permissions().mode() & 0o777, 0);
        untold.told(&copy.root).unwrap();
        // New work goes to a new folder and stays when the old one returns.
        fs::create_dir(&place).unwrap();
        fs::write(place.join(".DS_Store"), b"new").unwrap();
        copy.start().unwrap();
        // It is told at every start until it can be read.
        assert_eq!(told_folders(&copy), notices);
        mode(&copy.root.join(&aside), 0o755);
        let (refused, _) = copy.start().unwrap();
        assert!(!copy.root.join(&aside).exists());
        assert_eq!(refused, BTreeSet::from(["loose".to_owned()]));
        checkpoints(&copy, refused).remove_leftovers();
        assert!(copy.root.join("documents/loose").is_dir());
        fs::remove_file(place.join(".DS_Store")).unwrap();
        assert_eq!(copy.files(), before);
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_store_or_protection_folder_does_not_stop_the_start() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let copy = Copy::new();
    copy.document("book");
    let records = copy.root.join("signed-originals");
    fs::create_dir(&records).unwrap();
    mode(&records, 0o000);
    if fs::read_dir(&records).is_ok() {
        return; // Root reads everything.
    }
    // Which documents are protected is unknown, so none of them opens.
    let (refused, _) = copy.start().unwrap();
    assert_eq!(refused, BTreeSet::from(["book".to_owned()]));
    assert!(records.exists());
    let untold = left_out::untold(&copy.root);
    let strings = crate::shell::catalog::Strings::new(0);
    let notices = untold.notices(&copy.root, &strings);
    assert!(notices[0].contains(records.to_str().unwrap()));
    mode(&records, 0o755);
    assert!(copy.start().unwrap().0.is_empty());

    let before = copy.files();
    mode(&copy.root, 0o000);
    assert!(copy.start().unwrap().0.is_empty());
    assert!(copy.files().is_empty());
    let beside = copy.root.parent().unwrap();
    let aside = fsio::list(beside)
        .unwrap()
        .into_iter()
        .find(|name| name.starts_with("document-store.unread-"))
        .unwrap();
    let untold = left_out::untold(&copy.root);
    let notices = untold.notices(&copy.root, &strings);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(&aside), "{notices:?}");
    mode(&beside.join(&aside), 0o755);
    fs::remove_dir_all(&copy.root).unwrap();
    fs::rename(beside.join(&aside), &copy.root).unwrap();
    assert_eq!(copy.files(), before);
}

#[cfg(unix)]
#[test]
fn a_document_directory_that_cannot_be_read_is_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let copy = Copy::new();
    let dir = copy.document("book");
    copy.window("one", &["book"]);
    let before = copy.files();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_as_root = fs::read_dir(&dir).is_ok();
    let started = copy.start();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let refused = started.unwrap().0;
    assert_eq!(refused.contains("book"), !readable_as_root);
    assert_eq!(copy.files(), before);
}

#[test]
fn activation_child() {
    let Some(base) = std::env::var_os(CHILD_ENV).map(PathBuf::from) else {
        return;
    };
    let profile = base.join("EVB Viewer");
    let chosen = Chosen::find_in(&profile, None, &base.join("evb-viewer-state")).unwrap();
    let prepared = prepare_in(
        &profile,
        chosen,
        &ReleaseTag::parse_version(VERSION).unwrap(),
        plenty,
    )
    .unwrap();
    prepared.activation.unwrap().ready(2).unwrap();
}

/// Runs `test` of this binary on `base` and kills it for real at `stage`.
pub(super) fn kill_child_at(test: &str, env: &str, base: &Path, stage: &str) {
    let marker = base.join("reached");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1"])
        .env(env, base)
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
    fs::remove_file(marker).unwrap();
}

/// The start of a child process on `copy`, killed when it reaches `stage`.
fn kill_at(copy: &Copy, stage: &str) {
    kill_child_at(
        "store::installed::tests::activation_child",
        CHILD_ENV,
        &copy.base,
        stage,
    );
    eprintln!("activation: killed child at {stage}");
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
        kill_at(&copy, stage);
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

fn denied(times: usize) -> impl FnMut() -> io::Result<()> {
    let mut left = times;
    move || {
        if left == 0 {
            return Ok(());
        }
        left -= 1;
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

fn stores_beside(copy: &Copy) -> Vec<PathBuf> {
    let beside = copy.root.parent().unwrap();
    fsio::list(beside)
        .unwrap()
        .into_iter()
        .filter(|name| name.starts_with("document-store.unread-"))
        .map(|name| beside.join(name))
        .collect()
}

/// The stores without unsaved work that made room for a returned one.
fn replaced(copy: &Copy) -> Vec<PathBuf> {
    let beside = copy.root.parent().unwrap();
    fsio::list(beside)
        .unwrap()
        .into_iter()
        .filter(|name| name.starts_with("document-store.replaced-"))
        .map(|name| beside.join(name))
        .collect()
}

/// A window that shows `source`, or without one a document only the store can hold. Returns its record.
fn showing(copy: &Copy, name: &str, source: Option<&Path>, directory: Option<&str>) -> PathBuf {
    let tab = json!({"tabId":"shown","paneId":"pane","fileName":"plain.pdf","sourceRef":source,
        "requiresSaveAsOnFirstSave":source.is_none(),"currentPage":3,"zoom":null,"zoomMode":null});
    let tabs = directory.map_or_else(|| json!({}), |id| json!({"shown":{"directory":id}}));
    let record = json!({"version":1,"tabs":tabs,
        "layout":{"checkpoint":{"version":1,"capturedAt":3,"activePaneId":"pane",
            "activeTabId":"shown","layout":null,
            "panes":[{"paneId":"pane","tabIds":["shown"],"activeTabId":"shown"}],
            "tabs":[tab]}}});
    let file = copy.root.join("workspaces").join(format!("{name}.json"));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, record.to_string()).unwrap();
    file
}

/// An open PDF without unsaved changes, as a session leaves its directory.
fn unchanged_document(copy: &Copy, id: &str) -> PathBuf {
    let source = copy.base.join("plain.pdf");
    fs::write(&source, b"%PDF-1.4\n").unwrap();
    let dir = copy.root.join("documents").join(id);
    fs::create_dir_all(&dir).unwrap();
    let mut manifest = Manifest::new("pdf".into(), Some("plain.pdf".into()));
    manifest.destination = Some(source.to_string_lossy().into());
    manifest.baseline = witness::file_witness(&source, false).unwrap();
    fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
    source
}

/// The notice that names `place` as one with work in it.
fn work_kept_in(place: &Path) -> String {
    let strings = crate::shell::catalog::Strings::new(0);
    left_out::notice(&strings, "errors.workspace.storeLeftOut", place)
}

fn told_folders(copy: &Copy) -> Vec<String> {
    let strings = crate::shell::catalog::Strings::new(0);
    left_out::untold(&copy.root).notices(&copy.root, &strings)
}

thread_local! {
    static STORE_WAITS: std::cell::RefCell<Option<Vec<u64>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn record_store_wait(ms: u64) -> bool {
    STORE_WAITS.with_borrow_mut(|waits| {
        let Some(waits) = waits else { return false };
        waits.push(ms);
        true
    })
}

fn start_with_denials(copy: &Copy, failures: usize, expected: &[u64]) -> BTreeSet<String> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            hooks::clear();
            STORE_WAITS.take();
        }
    }

    let _reset = Reset;
    STORE_WAITS.set(Some(Vec::new()));
    let attempts = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = attempts.clone();
    let mut refuse = denied(failures);
    hooks::on("store-read", move || {
        count.set(count.get() + 1);
        refuse()
    });
    let refused = copy.start().unwrap().0;
    assert_eq!(attempts.get(), expected.len() + 1);
    assert_eq!(STORE_WAITS.take().unwrap(), expected);
    refused
}

/// A store with work that the last start could not read, and its files.
fn set_aside_store() -> (Copy, std::collections::BTreeMap<PathBuf, Vec<u8>>) {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    fs::create_dir(copy.root.join("signed-originals")).unwrap();
    let before = copy.files();
    assert!(start_with_denials(&copy, usize::MAX, &[100, 200, 300, 400, 500, 500]).is_empty());
    assert!(copy.files().is_empty());
    assert_eq!(stores_beside(&copy).len(), 1);
    (copy, before)
}

#[test]
fn a_passing_read_error_sets_nothing_aside() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    let records = copy.root.join("signed-originals");
    fs::create_dir(&records).unwrap();
    let original = copy.base.join("book").join("same.pdf");
    signed::write(&copy.root, "book", &signed::capture(&original)).unwrap();
    fs::create_dir(copy.root.join("left-out")).unwrap();
    fs::write(copy.root.join("left-out/left-out.json"), b"{}").unwrap();
    let before = copy.files();
    for point in [
        "store-read",
        "store-folder-read",
        "store-record-read",
        "left-out-read",
    ] {
        let refused = if point == "store-read" {
            start_with_denials(&copy, 3, &[100, 200, 300])
        } else {
            // Exercise the real scheduler for the other read failures.
            hooks::on(point, denied(3));
            let refused = copy.start().unwrap().0;
            hooks::clear();
            refused
        };
        assert!(refused.is_empty(), "{point}: {refused:?}");
        assert_eq!(copy.files(), before, "{point}");
        assert!(stores_beside(&copy).is_empty(), "{point}");
        assert!(left_out::untold(&copy.root).is_empty(), "{point}");
    }
}

#[test]
fn a_store_set_aside_returns_while_the_new_one_holds_no_work() {
    let (copy, before) = set_aside_store();
    let aside = stores_beside(&copy).remove(0);
    let notices = told_folders(&copy);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(aside.to_str().unwrap()), "{notices:?}");
    // The session leaves a window with only the Start page.
    copy.window("two", &[]);
    assert!(copy.start().unwrap().0.is_empty());
    assert_eq!(copy.files(), before);
    assert!(stores_beside(&copy).is_empty());
    assert!(left_out::untold(&copy.root).is_empty());
}

/// Nearly everybody opens a PDF after a failed start. That is no work: the old store returns, and the PDF
/// opens in its own window beside it.
#[test]
fn a_store_set_aside_returns_when_the_new_one_only_shows_unchanged_files() {
    use crate::workspace::checkpoint::Stored;
    let (copy, before) = set_aside_store();
    let source = unchanged_document(&copy, "plain");
    let record = showing(&copy, "two", Some(&source), Some("plain"));
    let new = copy.files();
    assert!(copy.start().unwrap().0.is_empty());
    let mut now = copy.files();
    let carried = Stored::decode(&now.remove(&record).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(now, before);
    let tab = &carried.workspace.tabs[0];
    assert_eq!(tab.source_ref.as_deref(), source.to_str());
    assert_eq!(tab.current_page, Some(3));
    assert!(carried.directories.is_empty());
    assert!(stores_beside(&copy).is_empty());
    assert!(left_out::untold(&copy.root).is_empty());
    // The new store is renamed as it was.
    let kept = replaced(&copy);
    assert_eq!(kept.len(), 1);
    for (path, bytes) in &new {
        let place = kept[0].join(path.strip_prefix(&copy.root).unwrap());
        assert_eq!(&fs::read(place).unwrap(), bytes);
    }
    // Nothing moves at the next start.
    let now = copy.files();
    copy.start().unwrap();
    assert_eq!(copy.files(), now);
    assert_eq!(replaced(&copy), kept);
}

/// A version left at an unknown place and a damaged list in the profile lie outside of both stores.
#[test]
fn a_store_that_returns_takes_over_what_lies_outside_of_the_new_one() {
    let (copy, _) = set_aside_store();
    copy.window("two", &[]);
    left_out::untold(&copy.root).told(&copy.root).unwrap();
    let list = copy.base.join("kept-original-notices.json.5.corrupt");
    fs::write(&list, b"{ damaged").unwrap();
    let lists = || left_out::Untold::default().with_lists(&copy.root, &copy.base);
    assert!(!lists().is_empty());
    lists().told(&copy.root).unwrap();
    let record = copy.root.join("left-out/left-out.json");
    let mut left: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let publish = left_out::publish("/files/half.pdf", None);
    left["publishes"] = json!({ publish: "due" });
    fs::write(&record, left.to_string()).unwrap();
    assert!(copy.start().unwrap().0.is_empty());
    assert!(stores_beside(&copy).is_empty(), "the old store is back");
    let strings = crate::shell::catalog::Strings::new(0);
    let untold = left_out::untold(&copy.root);
    let notices = untold.notices(&copy.root, &strings);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("/files"), "{notices:?}");
    assert!(lists().is_empty(), "the reader knows of this one");
}

/// A window that cannot be carried over is told with the place of its record.
#[test]
fn a_window_not_carried_over_is_named_once() {
    let (copy, before) = set_aside_store();
    let source = unchanged_document(&copy, "plain");
    // The old store has a record of this name.
    showing(&copy, "one", Some(&source), None);
    assert!(copy.start().unwrap().0.is_empty());
    assert_eq!(copy.files(), before);
    let kept = replaced(&copy).remove(0);
    let notices = told_folders(&copy);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(kept.to_str().unwrap()), "{notices:?}");
    left_out::untold(&copy.root).told(&copy.root).unwrap();
    assert!(left_out::untold(&copy.root).is_empty());
    assert!(kept.join("workspaces/one.json").exists());
}

#[test]
fn a_store_set_aside_never_returns_over_new_work() {
    for work in [
        "draft",
        "partial",
        "revision",
        "unreadable",
        "unsaved",
        "missing",
        "unknown",
    ] {
        let (copy, before) = set_aside_store();
        let dir = copy.root.join("documents/plain");
        match work {
            "partial" => {
                let source = unchanged_document(&copy, "plain");
                let file = showing(&copy, "two", Some(&source), Some("plain"));
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                value["layout"]["checkpoint"]["tabs"][0]["zoom"] = json!("broken");
                fs::write(file, value.to_string()).unwrap();
            }
            "draft" => {
                let source = unchanged_document(&copy, "plain");
                showing(&copy, "two", Some(&source), Some("plain"));
                let file = dir.join("manifest.json");
                let mut manifest = manifest::decode_bytes(&fs::read(&file).unwrap()).unwrap();
                manifest.drafts = Some("drafts-abc.json".into());
                fs::write(&file, manifest::encode_bytes(&manifest)).unwrap();
                fs::write(dir.join("drafts-abc.json"), b"{}").unwrap();
            }
            "revision" => {
                copy.document("new");
            }
            "unreadable" => {
                unchanged_document(&copy, "plain");
                fs::write(dir.join("manifest.json"), b"{").unwrap();
            }
            "unsaved" => {
                showing(&copy, "two", None, None);
            }
            // An import cut between its windows and its documents leaves this.
            "missing" => {
                let source = copy.base.join("plain.pdf");
                showing(&copy, "two", Some(&source), Some("gone"));
            }
            _ => {
                unchanged_document(&copy, "plain");
                fs::write(copy.root.join("documents/a.pdf"), b"?").unwrap();
            }
        }
        let new = copy.files();
        let aside = stores_beside(&copy).remove(0);
        for _ in 0..2 {
            copy.start().unwrap();
            assert_eq!(copy.files(), new, "{work}");
            assert_eq!(stores_beside(&copy), std::slice::from_ref(&aside), "{work}");
            assert!(replaced(&copy).is_empty(), "{work}");
            // The notice stays, however often it was shown.
            let notices = told_folders(&copy);
            assert_eq!(notices.len(), 1, "{work}: {notices:?}");
            assert!(notices[0].contains(aside.to_str().unwrap()), "{notices:?}");
            left_out::untold(&copy.root).told(&copy.root).unwrap();
        }
        fs::remove_dir_all(&copy.root).unwrap();
        copy.start().unwrap();
        assert_eq!(copy.files(), before, "{work}");
    }
}

#[test]
fn a_return_cut_between_its_renames_ends_at_the_next_start() {
    let (copy, before) = set_aside_store();
    copy.window("two", &[]);
    // As a crash there: the old store has not moved yet and the new one is out of its place.
    hooks::on("store-return", || Err(io::Error::other("cut")));
    hooks::on("profile-checked", || Err(io::Error::other("cut")));
    assert!(copy.start().is_err());
    hooks::clear();
    assert!(!copy.root.exists());
    assert_eq!(stores_beside(&copy).len(), 1);
    assert_eq!(replaced(&copy).len(), 1);
    assert!(copy.start().unwrap().0.is_empty());
    assert_eq!(copy.files(), before);
    assert!(stores_beside(&copy).is_empty());
}

/// The tabs of the new store come along wherever the return was cut.
#[test]
fn a_cut_return_loses_no_tab() {
    for point in ["store-carried", "store-return"] {
        let (copy, before) = set_aside_store();
        let source = unchanged_document(&copy, "plain");
        let record = showing(&copy, "two", Some(&source), Some("plain"));
        // As a crash there: the return ends at the point, and the start a step later.
        hooks::on(point, || Err(io::Error::other("cut")));
        hooks::on("profile-checked", || Err(io::Error::other("cut")));
        assert!(copy.start().is_err());
        hooks::clear();
        assert_eq!(stores_beside(&copy).len(), 1, "{point}");
        assert!(copy.start().unwrap().0.is_empty());
        let mut now = copy.files();
        let carried = now.remove(&record).expect(point);
        assert!(String::from_utf8(carried).unwrap().contains("plain.pdf"));
        assert_eq!(now, before, "{point}");
        assert_eq!(replaced(&copy).len(), 1, "{point}");
        assert!(left_out::untold(&copy.root).is_empty(), "{point}");
    }
}

/// The reader saved in the new store, and then the drive with the file was unplugged or another program
/// wrote the file. Only the new store has that version now, so its place is told, also after a cut.
#[test]
fn a_replaced_store_with_the_only_copy_of_a_saved_file_is_named() {
    let mut wrong = Vec::new();
    for (file, cut) in [
        ("there", None),
        ("gone", None),
        ("gone", Some("store-carried")),
        ("gone", Some("store-return")),
        ("saved as opened, gone", None),
        ("changed", None),
        ("changed with its size and time", None),
        ("copied back", None),
    ] {
        let (copy, before) = set_aside_store();
        let source = unchanged_document(&copy, "plain");
        fs::write(&source, b"%PDF-1.4\nsaved\n").unwrap();
        let dir = copy.root.join("documents/plain");
        fs::copy(&source, dir.join("r2.pdf")).unwrap();
        let mut manifest =
            manifest::decode_bytes(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        manifest.baseline = witness::file_witness(&source, false).unwrap();
        let mut current = Revision::new(2, "r2.pdf".into(), 15);
        current.witness = manifest.baseline.clone();
        current.open_only = file.starts_with("saved as opened");
        manifest.current = Some(current);
        manifest.next = 3;
        assert!(!manifest.is_dirty());
        fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
        let record = showing(&copy, "two", Some(&source), Some("plain"));
        match file {
            "gone" | "saved as opened, gone" => fs::remove_file(&source).unwrap(),
            "changed with its size and time" => {
                let time = fs::metadata(&source).unwrap().modified().unwrap();
                fs::write(&source, b"%PDF-1.4\nother\n").unwrap();
                let file = fs::File::options().write(true).open(&source).unwrap();
                file.set_modified(time).unwrap();
            }
            "copied back" => {
                fs::remove_file(&source).unwrap();
                fs::copy(dir.join("r2.pdf"), &source).unwrap();
            }
            "changed" => fs::write(&source, b"%PDF-1.4\nof another program\n").unwrap(),
            _ => {}
        }
        if let Some(point) = cut {
            hooks::on(point, || Err(io::Error::other("cut")));
            hooks::on("profile-checked", || Err(io::Error::other("cut")));
            assert!(copy.start().is_err());
            hooks::clear();
        }
        assert!(copy.start().unwrap().0.is_empty());
        let mut now = copy.files();
        assert!(now.remove(&record).is_some(), "{file}");
        assert_eq!(now, before, "{file}");
        let kept = replaced(&copy).remove(0);
        assert!(kept.join("documents/plain/r2.pdf").exists(), "{file}");
        let notices = told_folders(&copy);
        let is_in_the_file = ["there", "copied back"].contains(&file);
        if notices.is_empty() != is_in_the_file {
            wrong.push(file);
            continue;
        }
        if is_in_the_file {
            continue;
        }
        assert_eq!(notices, [work_kept_in(&kept)], "{file}");
        left_out::untold(&copy.root).told(&copy.root).unwrap();
        copy.start().unwrap();
        assert!(left_out::untold(&copy.root).is_empty(), "{file}");
    }
    assert!(wrong.is_empty(), "named or silent by mistake: {wrong:?}");
}

/// A document in `copy` whose Save to a separate folder was cut at `point`, or was confirmed without one.
/// The folder is away after it, or with `folder_stays` only what was in it. Returns the file and the directory.
fn saved_until(copy: &Copy, point: Option<&str>, folder_stays: bool) -> (PathBuf, PathBuf) {
    let drive = copy.base.join("drive");
    fs::create_dir(&drive).unwrap();
    let file = drive.join("plain.pdf");
    fs::write(&file, b"%PDF-1.4\n").unwrap();
    let store = Store {
        root: copy.root.clone(),
        refused: Default::default(),
        owner: None,
    };
    fs::create_dir_all(copy.root.join("documents")).unwrap();
    let dir = copy.root.join("documents/plain");
    let mut document = DocumentDirectory::create(
        &store,
        Name::File("plain.pdf"),
        Some("plain".into()),
        Init::Destination(&file),
    )
    .unwrap();
    document
        .mutate(None, Mutation::new(Change::Append(b"edited\n")))
        .unwrap();
    let state = document.state();
    // A tab names the file as the store does. Without the folder no other spelling of it can be matched, such
    // as the short name of the temporary folder on Windows, and its document stays.
    let named = PathBuf::from(state.destination.clone().unwrap());
    // What a crash at the point leaves, without what a failed Save still writes.
    let at_the_cut = copy.base.join("cut");
    if let Some(point) = point {
        let (from, to) = (dir.clone(), at_the_cut.clone());
        hooks::on(point, move || {
            fs::create_dir(&to)?;
            for name in fsio::list(&from)? {
                fs::copy(from.join(&name), to.join(&name))?;
            }
            Err(io::Error::other(crate::store::drill::Forced))
        });
    }
    let saved = document.save(SaveOptions {
        expected: state.current.map(|current| current.id),
        byte_revision: Some(state.byte_revision),
        ..SaveOptions::default()
    });
    hooks::clear();
    drop(document);
    if point.is_some() {
        fs::remove_dir_all(&dir).unwrap();
        fs::rename(&at_the_cut, &dir).unwrap();
    } else {
        saved.unwrap();
    }
    fs::remove_dir_all(&drive).unwrap();
    if folder_stays {
        fs::create_dir(&drive).unwrap();
    }
    (named, dir)
}

/// Only a Save that was confirmed makes a document clean. One that was cut is work, also while its file
/// is out of reach: it stays at every start, and no returned store takes its place.
#[test]
fn a_cut_save_stays_while_its_file_is_out_of_reach() {
    for point in [
        None,
        Some("s2a-committed"),
        Some("s3-staged"),
        Some("s4-replaced"),
        Some("s5-before-acknowledge"),
    ] {
        for (folder_stays, shown) in [(false, true), (false, false), (true, true), (true, false)] {
            let case = format!("{point:?}, folder stays: {folder_stays}, shown: {shown}");
            let copy = Copy::new();
            let (file, dir) = saved_until(&copy, point, folder_stays);
            if shown {
                showing(&copy, "two", Some(&file), Some("plain"));
            }
            for start in 1..=2 {
                let refused = copy.start().unwrap().0;
                let checkpoints = checkpoints(&copy, refused);
                checkpoints.plan_claim().unwrap();
                checkpoints.remove_leftovers();
                assert_eq!(dir.exists(), point.is_some(), "{case}, start {start}");
                if point.is_some() {
                    // As the tab opens it, which settles what the Save left.
                    let document = DocumentDirectory::open(&checkpoints.store, "plain").unwrap();
                    assert!(document.state().dirty, "{case}, start {start}");
                    let length = document.state().current.unwrap().length;
                    let bytes = document.read(0, length).unwrap();
                    assert_eq!(bytes, b"%PDF-1.4\nedited\n", "{case}, start {start}");
                }
            }

            let (copy, _) = set_aside_store();
            let (file, dir) = saved_until(&copy, point, folder_stays);
            if shown {
                showing(&copy, "two", Some(&file), Some("plain"));
            }
            copy.start().unwrap();
            assert_eq!(dir.exists(), point.is_some(), "{case}");
            assert_eq!(
                replaced(&copy).len(),
                usize::from(point.is_none()),
                "{case}"
            );
            // The other store came back, or still waits beside the work.
            assert_eq!(
                stores_beside(&copy).len(),
                usize::from(point.is_some()),
                "{case}"
            );
        }
    }
}

/// A record that is only partly there says nothing about the Save, so its document is work.
#[test]
fn a_partly_written_record_keeps_its_document_and_its_store() {
    for aside in [false, true] {
        let copy = if aside {
            set_aside_store().0
        } else {
            Copy::new()
        };
        let (_, dir) = saved_until(&copy, None, false);
        let record = dir.join("manifest.json");
        let bytes = fs::read(&record).unwrap();
        fs::write(&record, &bytes[..bytes.len() / 2]).unwrap();
        for _ in 0..2 {
            let refused = copy.start().unwrap().0;
            let checkpoints = checkpoints(&copy, refused);
            checkpoints.plan_claim().unwrap();
            checkpoints.remove_leftovers();
            assert!(fsio::list(&dir).unwrap().len() > 1);
            assert!(replaced(&copy).is_empty());
        }
    }
}

/// The app stopped after a store took the place of another one and before it named that one. Then the store
/// itself makes room for an older one, which must name the place now.
#[test]
fn a_place_nobody_was_told_about_outlives_the_store_that_names_it() {
    let (copy, _) = set_aside_store();
    let first = stores_beside(&copy).remove(0);
    showing(&copy, "second", Some(&copy.base.join("other.pdf")), None);
    let away = copy.base.join("away");
    fs::rename(&first, &away).unwrap();
    hooks::on("store-read", denied(usize::MAX));
    copy.start().unwrap();
    hooks::clear();
    let (file, _) = saved_until(&copy, None, false);
    showing(&copy, "third", Some(&file), Some("plain"));

    // The second store returns.
    copy.start().unwrap();
    let kept = replaced(&copy).remove(0);
    assert!(kept.join("documents/plain").is_dir());
    assert_eq!(told_folders(&copy).len(), 1);

    // Nobody saw that, and the first store returns.
    fs::rename(&away, &first).unwrap();
    copy.start().unwrap();
    assert_eq!(replaced(&copy).len(), 2);
    let notices = told_folders(&copy);
    assert_eq!(notices, [work_kept_in(&kept)]);
    left_out::untold(&copy.root).told(&copy.root).unwrap();
    copy.start().unwrap();
    assert!(left_out::untold(&copy.root).is_empty());
}

/// A folder or a file this version does not know can hold work of a later one.
#[test]
fn a_store_with_an_unknown_document_folder_or_file_is_not_replaced() {
    for (id, has_record) in [("later version", false), ("later", false), ("plain", true)] {
        let (copy, _) = set_aside_store();
        let folder = copy.root.join("documents").join(id);
        fs::create_dir_all(&folder).unwrap();
        if has_record {
            unchanged_document(&copy, id);
        }
        fs::write(folder.join("work.later"), b"unsaved").unwrap();
        copy.start().unwrap();
        assert!(folder.join("work.later").exists(), "{id}");
        assert!(replaced(&copy).is_empty(), "{id}");
        assert_eq!(stores_beside(&copy).len(), 1, "{id}");
    }
}

/// Where the documents cannot be listed, nothing proves that their files hold what was saved.
#[test]
fn a_replaced_store_whose_documents_cannot_be_listed_is_named() {
    let (copy, _) = set_aside_store();
    let source = unchanged_document(&copy, "plain");
    showing(&copy, "two", Some(&source), Some("plain"));
    hooks::on("only-copies-read", || Err(io::Error::other("refused")));
    copy.start().unwrap();
    hooks::clear();
    let kept = replaced(&copy).remove(0);
    let notices = told_folders(&copy);
    assert_eq!(notices, [work_kept_in(&kept)]);
}

#[test]
fn an_unreadable_left_out_folder_does_not_stop_the_start() {
    let copy = Copy::new();
    copy.document("book");
    copy.window("one", &["book"]);
    fs::create_dir(copy.root.join("documents/loose")).unwrap();
    let folder = copy.root.join("left-out");
    fs::create_dir(&folder).unwrap();
    let list: &[u8] = br#"{"documents":{"loose":"settled"}}"#;
    fs::write(folder.join("left-out.json"), list).unwrap();
    let before = copy.files();
    hooks::on("left-out-read", denied(usize::MAX));
    let refused = copy.start().unwrap().0;
    hooks::clear();
    // The list may have named every directory without a manifest.
    assert_eq!(refused, BTreeSet::from(["loose".to_owned()]));
    assert_eq!(copy.files(), before);
    let aside = fsio::list(&copy.root)
        .unwrap()
        .into_iter()
        .find(|name| name.starts_with("left-out.unread-"))
        .unwrap();
    let kept = copy.root.join(&aside).join("left-out.json");
    assert_eq!(fs::read(kept).unwrap(), list);
    let notices = told_folders(&copy);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(&aside), "{notices:?}");
    left_out::untold(&copy.root).told(&copy.root).unwrap();
    assert_eq!(copy.start().unwrap().0, refused);
    assert!(left_out::untold(&copy.root).is_empty());

    // Even where the folder cannot be moved, only what it may name is left alone.
    hooks::on("left-out-read", denied(usize::MAX));
    hooks::on("store-aside", denied(usize::MAX));
    let started = copy.start();
    hooks::clear();
    assert_eq!(started.unwrap().0, refused);
    assert_eq!(copy.files(), before);
}

#[test]
fn what_can_be_neither_read_nor_moved_stays_and_the_app_starts() {
    for (point, place) in [
        ("store-read", "document-store"),
        ("store-folder-read", "documents"),
    ] {
        let copy = Copy::new();
        copy.document("book");
        copy.window("one", &["book"]);
        let before = copy.files();
        hooks::on(point, denied(usize::MAX));
        hooks::on("store-aside", denied(usize::MAX));
        let started = copy.start();
        hooks::clear();
        // Nothing checked the document, so it does not open now.
        assert_eq!(started.unwrap().0, BTreeSet::from(["book".to_owned()]));
        assert_eq!(copy.files(), before, "{point}");
        let notices = told_folders(&copy);
        assert!(
            notices.iter().any(|notice| notice.contains(place)),
            "{notices:?}"
        );
        assert!(copy.start().unwrap().0.is_empty(), "{point}");
        assert_eq!(copy.files(), before, "{point}");
    }
}

/// The copy counts only once it holds the same bytes. Whatever else took its name stays.
#[test]
fn a_copy_of_unsaved_changes_is_whole_and_named_until_the_reader_closes_it() {
    let copy = Copy::new();
    copy.document("plain");
    copy.document("book");
    assert!(copy.start().unwrap().0.is_empty());
    let drafts = copy.base.join("drafts-1.json");
    fs::write(&drafts, b"{\"all\":1}").unwrap();
    let keep = |document| left_out::keep_changes(&copy.root, document, "drafts-1.json", &drafts);
    let folder = copy.root.join("left-out");
    let usual = folder.join("plain.drafts-1.json");
    let first = keep("plain").unwrap();
    assert_eq!(first, usual);
    assert_eq!(keep("plain").unwrap(), usual);
    fs::write(&usual, b"{\"al").unwrap();
    let second = keep("plain").unwrap();
    assert_ne!(second, usual);
    assert_eq!(fs::read(&second).unwrap(), fs::read(&drafts).unwrap());
    assert_eq!(fs::read(&usual).unwrap(), b"{\"al");
    assert_eq!(keep("plain").unwrap(), second);
    fs::remove_file(&usual).unwrap();
    let taken = folder.join("book.drafts-1.json");
    fs::create_dir(&taken).unwrap();
    let third = keep("book").unwrap();
    assert_eq!(fs::read(&third).unwrap(), fs::read(&drafts).unwrap());
    assert!(taken.is_dir());
    fs::remove_dir(&taken).unwrap();
    // Without the draft nothing is written, and the error keeps the caller from going on.
    let gone = copy.base.join("gone.json");
    assert!(left_out::keep_changes(&copy.root, "book", "gone.json", &gone).is_err());

    // Shown is not closed.
    let due = || {
        let mut untold = left_out::untold(&copy.root);
        let mut copies = untold.take_copies(&copy.root);
        untold.told(&copy.root).unwrap();
        copies.sort();
        copies
    };
    let mut both = vec![second.clone(), third.clone()];
    both.sort();
    assert_eq!(due(), both);
    assert_eq!(due(), both);
    left_out::seen(&second).unwrap();
    left_out::seen(&third).unwrap();
    assert!(due().is_empty());
    // The first Save names it once more, and only the first.
    assert_eq!(
        left_out::name_again(&copy.root, "book").unwrap(),
        std::slice::from_ref(&third)
    );
    assert_eq!(due(), [third]);
    assert!(left_out::name_again(&copy.root, "book").unwrap().is_empty());
}

#[test]
fn a_missing_document_folder_cannot_confirm_a_missing_earlier_draft() {
    let copy = Copy::new();
    let folder = copy.document("book");
    let earlier = "drafts-1.json";
    fs::write(folder.join(earlier), b"earlier text").unwrap();
    let away = copy.base.join("away");
    fs::rename(&folder, &away).unwrap();
    assert!(left_out::keep_earlier(&copy.root, "book", earlier).is_err());
    assert!(left_out::untold(&copy.root).is_empty());
    fs::rename(away, folder).unwrap();
    left_out::keep_earlier(&copy.root, "book", earlier).unwrap();
    let copies = left_out::name_again(&copy.root, "book").unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(fs::read(&copies[0]).unwrap(), b"earlier text");
}

#[test]
fn two_failed_index_writes_leave_only_one_copy_beside_a_taken_name() {
    let copy = Copy::new();
    let name = "drafts-1.json";
    let source = copy.document("book").join(name);
    fs::write(&source, b"earlier text").unwrap();
    let folder = copy.root.join("left-out");
    fs::create_dir_all(&folder).unwrap();
    let taken = folder.join("book.drafts-1.json");
    fs::write(&taken, b"other text").unwrap();
    let keep = || left_out::keep_changes(&copy.root, "book", name, &source);
    let watched = folder.clone();
    hooks::on("manifest-temp-written", move || {
        if fsio::list(&watched)?
            .iter()
            .any(|name| inspection::interrupted_write(name) == Some("left-out.json"))
        {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    });
    let mut counts = Vec::new();
    for _ in 0..2 {
        assert_eq!(keep().unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(!folder.join("left-out.json").exists());
        counts.push(fs::read_dir(&folder).unwrap().count());
    }
    hooks::clear();
    assert_eq!(counts, [2, 2]);
    let kept = keep().unwrap();
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);
    assert_eq!(fs::read(&taken).unwrap(), b"other text");
    assert_eq!(fs::read(&kept).unwrap(), b"earlier text");
    assert_eq!(left_out::name_again(&copy.root, "book").unwrap(), [kept]);
}

fn recovery_copy() -> (Copy, PathBuf, PathBuf) {
    let copy = Copy::new();
    let source = copy.document("book").join("drafts-1.json");
    fs::write(&source, b"earlier text").unwrap();
    let kept = left_out::keep_changes(&copy.root, "book", "drafts-1.json", &source).unwrap();
    (copy, source, kept)
}

#[test]
fn recovery_copy_sync_failure_does_not_make_a_second_copy() {
    let (copy, source, kept) = recovery_copy();
    hooks::on("full-sync", denied(1));
    let result = left_out::keep_changes(&copy.root, "book", "drafts-1.json", &source);
    hooks::clear();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(left_out::untold(&copy.root).take_copies(&copy.root), [kept]);
}

#[cfg(unix)]
#[test]
fn recovery_copy_needs_a_durable_folder_even_after_a_restart() {
    let copy = Copy::new();
    let source = copy.document("book").join("drafts-1.json");
    fs::write(&source, b"earlier text").unwrap();
    let keep = || left_out::keep_changes(&copy.root, "book", "drafts-1.json", &source);
    hooks::on("full-sync", denied(1));
    let result = keep();
    hooks::clear();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    let due = || left_out::untold(&copy.root).take_copies(&copy.root);
    assert!(due().is_empty());

    // Refuse the directory sync once the copy has a visible name.
    let kept = copy.root.join("left-out/book.drafts-1.json");
    let watched = kept.clone();
    hooks::on("full-sync", move || {
        if watched.exists() {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    });
    let result = keep();
    let promised = due();
    hooks::clear();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert!(promised.is_empty());
    assert_eq!(due(), std::slice::from_ref(&kept));
    assert_eq!(keep().unwrap(), kept);
    fs::remove_file(&kept).unwrap();
    fs::create_dir(&kept).unwrap();
    assert!(due().is_empty());
}

#[test]
fn recovery_copy_unreadable_at_save_is_still_owed() {
    let (copy, source, kept) = recovery_copy();
    fs::write(&source, b"later text").unwrap();
    let other = left_out::keep_changes(&copy.root, "book", "drafts-1.json", &source).unwrap();
    left_out::seen(&kept).unwrap();
    left_out::seen(&other).unwrap();
    let save = || left_out::name_again(&copy.root, "book").unwrap();
    hooks::hide_entry(&kept, io::ErrorKind::PermissionDenied);
    let first = save();
    hooks::clear();
    assert_eq!(first, [other]);
    assert_eq!(save(), [kept]);
    assert!(save().is_empty());
}

#[test]
fn recovery_copy_is_named_even_when_save_cannot_record_the_notice() {
    let (copy, _, kept) = recovery_copy();
    left_out::seen(&kept).unwrap();
    hooks::on("manifest-temp-written", denied(1));
    let names = left_out::name_again(&copy.root, "book");
    hooks::clear();
    assert_eq!(names.unwrap(), std::slice::from_ref(&kept));
    assert_eq!(left_out::name_again(&copy.root, "book").unwrap(), [kept]);
}

#[test]
fn recovery_copy_from_a_restored_index_must_belong_to_the_document() {
    let (copy, _, kept) = recovery_copy();
    let folder = copy.root.join("left-out");
    let wrong = "other.drafts-1.json";
    let outside = "../book.drafts-2.json";
    for name in [wrong, outside, "book.other.json"] {
        fs::write(folder.join(name), b"other work").unwrap();
    }
    let index = json!({
        "unsaved": {"book": wrong},
        "additionalUnsaved": {"book": [outside, "book.other.json", "book.drafts-1.json"]}
    });
    fs::write(folder.join("left-out.json"), index.to_string()).unwrap();
    assert_eq!(left_out::name_again(&copy.root, "book").unwrap(), [kept]);
}

/// A Mac share that knows no full sync: the copy of an earlier start is found again, not made once more.
#[cfg(unix)]
#[test]
fn a_share_without_a_full_sync_gets_no_second_copy_of_left_out_changes() {
    use crate::store::drill::testing;
    let copy = Copy::new();
    copy.document("book");
    let drafts = copy.base.join("drafts-1.json");
    fs::write(&drafts, b"unsaved").unwrap();
    testing::full_sync_answers(testing::ENOTSUP);
    let keep = || left_out::keep_changes(&copy.root, "book", "drafts-1.json", &drafts).unwrap();
    let (first, second) = (keep(), keep());
    testing::clear();
    assert_eq!(first, second);
    assert_eq!(fs::read(first).unwrap(), b"unsaved");
}

#[test]
fn an_unreadable_recovery_copy_is_named_as_unchecked_and_verified_later() {
    let (copy, source, kept) = recovery_copy();
    fs::write(&source, b"second draft").unwrap();
    let readable = left_out::keep_changes(&copy.root, "book", "drafts-2.json", &source).unwrap();

    // Every shipped language distinguishes unchecked copies from verified ones and names {path}.
    for language in 0..crate::shell::catalog::LANGUAGES.len() {
        let strings = crate::shell::catalog::Strings::new(language);
        let checked_text = left_out::notice(&strings, "errors.workspace.changesLeftOut", &kept);
        let unchecked_text =
            left_out::notice(&strings, "errors.workspace.changesLeftOutUnchecked", &kept);
        let place = format!("\u{2068}{}\u{2069}", kept.display());
        assert!(
            unchecked_text.contains(&place),
            "{language}: {unchecked_text}"
        );
        assert_ne!(unchecked_text, checked_text, "{language}");
    }

    // A copy whose flush fails stays out of checked copies, is named in the unchecked group,
    // is not marked told by `Untold::told`, and promotes once the check succeeds.
    hooks::on("full-sync", || Err(io::ErrorKind::StorageFull.into()));
    let mut untold = left_out::untold(&copy.root);
    assert!(!untold.is_empty());
    let notices = untold.notices(&copy.root, &crate::shell::catalog::Strings::new(0));
    let expected_unchecked = left_out::notice(
        &crate::shell::catalog::Strings::new(0),
        "errors.workspace.changesLeftOutUnchecked",
        &kept,
    );
    assert!(notices.contains(&expected_unchecked), "{notices:?}");
    assert!(untold.take_copies(&copy.root).is_empty());
    let mut unchecked = untold.take_unchecked_copies(&copy.root);
    unchecked.sort();
    let mut both = vec![kept.clone(), readable.clone()];
    both.sort();
    assert_eq!(unchecked, both);
    assert_eq!(
        left_out::verify_copies(&copy.root, &both),
        (Vec::new(), both.clone())
    );
    hooks::clear();
    assert_eq!(
        left_out::verify_copies(&copy.root, &both),
        (both.clone(), Vec::new())
    );

    // Real unreadable permissions on one copy split the two groups: the readable copy is checked
    // while the unreadable one is named as unchecked and verified separately once readable again.
    #[cfg(unix)]
    {
        mode(&kept, 0o000);
        if fs::File::open(&kept).is_ok() {
            // Running as root bypasses 0o000 file mode; restore and skip only the chmod check.
            mode(&kept, 0o600);
        } else {
            let mut untold = left_out::untold(&copy.root);
            let checked = untold.take_copies(&copy.root);
            let unchecked = untold.take_unchecked_copies(&copy.root);
            assert_eq!(checked, std::slice::from_ref(&readable));
            assert_eq!(unchecked, std::slice::from_ref(&kept));
            // Calling `told` must not settle an unchecked copy.
            let raw_untold = left_out::untold(&copy.root);
            raw_untold.told(&copy.root).unwrap();
            assert_eq!(
                left_out::untold(&copy.root).take_unchecked_copies(&copy.root),
                std::slice::from_ref(&kept)
            );
            assert_eq!(
                left_out::verify_copies(&copy.root, std::slice::from_ref(&kept)),
                (Vec::new(), vec![kept.clone()])
            );

            mode(&kept, 0o600);
            assert_eq!(
                left_out::verify_copies(&copy.root, std::slice::from_ref(&kept)),
                (vec![kept.clone()], Vec::new())
            );
            left_out::seen(&kept).unwrap();
            assert_eq!(
                left_out::verify_copies(&copy.root, std::slice::from_ref(&kept)),
                (Vec::new(), Vec::new())
            );
        }
    }

    // A non-regular entry at the copy name is dropped from both groups.
    fs::remove_file(&kept).unwrap();
    fs::create_dir(&kept).unwrap();
    assert_eq!(
        left_out::verify_copies(&copy.root, std::slice::from_ref(&kept)),
        (Vec::new(), Vec::new())
    );
}

/// When the notice list refuses writes during a Save that keeps an earlier version, the owed record
/// carries a visible kept name (and its hidden source) or the displaced name. Cutting the process
/// after the owed record is written — before the move, after the move, or after an external-change
/// Save — must not cause the next real start to refuse the document: it opens with its saved edits,
/// both versions exist, and the notice is told once.
#[test]
fn an_owed_kept_record_opens_cleanly_at_the_next_start() {
    use crate::store::kept_notices::{self, KeptCause};

    #[derive(Clone, Copy, Debug)]
    enum Cut {
        BeforeMove,
        AfterMove,
        AfterOtherProgramSave,
    }

    for cut in [Cut::BeforeMove, Cut::AfterMove, Cut::AfterOtherProgramSave] {
        let copy = Copy::new();
        copy.open().unwrap();
        kept_notices::begin(&copy.profile);
        let list = kept_notices::path(&copy.profile);

        let files = copy.base.join("files");
        fs::create_dir(&files).unwrap();
        let original = b"%PDF-1.4\noriginal bytes\n";
        let edit = b"% edit\n";
        let external = b"%PDF-1.4\nwritten by another program\n";
        let edited: Vec<u8> = [original.as_slice(), edit.as_slice()].concat();
        let book = files.join("Book.pdf");
        fs::write(&book, original).unwrap();

        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut document = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        document
            .mutate(None, Mutation::new(Change::Append(edit)))
            .unwrap();
        let state = document.state();
        let book = PathBuf::from(state.destination.clone().unwrap());
        let kept = book.with_file_name("Book (original).pdf");

        // Block the notice list so Save records an owed kept version in `manifest.unsettled`.
        fs::create_dir(&list).unwrap();
        let dir = copy.root.join("documents/book");
        let at_the_cut = copy.base.join("cut");
        let expected_earlier: &[u8];
        let expected_cause: KeptCause;
        match cut {
            Cut::BeforeMove => {
                hooks::on("s4-replaced", || {
                    Err(io::Error::other(crate::store::drill::Forced))
                });
                let (from, to) = (dir.clone(), at_the_cut.clone());
                hooks::on("kept-listed", move || {
                    fs::create_dir(&to)?;
                    for name in fsio::list(&from)? {
                        fs::copy(from.join(&name), to.join(&name))?;
                    }
                    Err(io::Error::other(crate::store::drill::Forced))
                });
                expected_earlier = original;
                expected_cause = KeptCause::FailedSave;
            }
            Cut::AfterMove => {
                hooks::on("s4-replaced", || {
                    Err(io::Error::other(crate::store::drill::Forced))
                });
                expected_earlier = original;
                expected_cause = KeptCause::FailedSave;
            }
            Cut::AfterOtherProgramSave => {
                let changed = book.clone();
                hooks::on("s4-checked", move || fs::write(&changed, external));
                expected_earlier = external;
                expected_cause = KeptCause::OtherProgram;
            }
        }

        let saved = document.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        drop(document);

        match cut {
            Cut::BeforeMove => {
                assert!(saved.is_err(), "{cut:?}: expected abort before move");
                assert!(!kept.exists(), "{cut:?}: kept name must not exist yet");
                fs::remove_dir_all(&dir).unwrap();
                fs::rename(&at_the_cut, &dir).unwrap();
            }
            Cut::AfterMove => {
                assert!(saved.is_err(), "{cut:?}: expected failed Save after move");
                assert_eq!(fs::read(&kept).unwrap(), original, "{cut:?}");
            }
            Cut::AfterOtherProgramSave => {
                assert!(
                    matches!(
                        saved,
                        Ok(SaveResult::Saved {
                            kept_original: Some(_),
                            acknowledgment_error: None,
                            ..
                        })
                    ),
                    "{cut:?}: {saved:?}"
                );
            }
        }

        // Next start: list is writable again.
        fs::remove_dir(&list).unwrap();
        kept_notices::begin(&copy.profile);
        let (refused, _) = copy.start().unwrap();
        assert!(
            refused.is_empty(),
            "{cut:?}: start must not refuse owed kept record, refused={refused:?}"
        );

        let store = Store {
            root: copy.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let mut opened = DocumentDirectory::open(&store, "book").unwrap();
        assert!(!opened.state().dirty, "{cut:?}");
        assert_eq!(fs::read(&book).unwrap(), edited, "{cut:?}");
        assert_eq!(fs::read(&kept).unwrap(), expected_earlier, "{cut:?}");

        let said = opened.take_kept_originals();
        assert_eq!(said.len(), 1, "{cut:?}: {said:?}");
        assert_eq!(said[0].kept, kept, "{cut:?}");
        assert_eq!(said[0].cause, expected_cause, "{cut:?}");

        let listed = kept_notices::find(&copy.profile, &book);
        assert_eq!(listed.len(), 1, "{cut:?}: {listed:?}");
        assert_eq!(listed[0].kept, kept, "{cut:?}");
        assert_eq!(listed[0].cause, expected_cause, "{cut:?}");

        // A further start does not repeat the notice.
        drop(opened);
        let (refused_again, _) = copy.start().unwrap();
        assert!(refused_again.is_empty(), "{cut:?}");
        let store_again = Store {
            root: copy.root.clone(),
            refused: refused_again.into(),
            owner: None,
        };
        let mut reopened = DocumentDirectory::open(&store_again, "book").unwrap();
        assert!(reopened.take_kept_originals().is_empty(), "{cut:?}");
        assert_eq!(kept_notices::find(&copy.profile, &book).len(), 1, "{cut:?}");
    }
}

/// Inspection still refuses an installed/owed record whose `temp` or `evbKeptFrom` source lies
/// outside the destination's folder, or is a non-regular entry (directory or symlink).
#[test]
fn inspection_refuses_foreign_or_non_regular_owed_record_paths() {
    use crate::store::kept_notices::KeptCause;

    let copy = Copy::new();
    let dir = copy.document("book");
    let files = fs::canonicalize(&copy.base).unwrap().join("files");
    let other = fs::canonicalize(&copy.base).unwrap().join("other");
    fs::create_dir(&files).unwrap();
    fs::create_dir(&other).unwrap();
    let book = files.join("Book.pdf");
    let kept = files.join("Book (original).pdf");
    // Use a sibling staging source (not `displaced_path`) so inspection must validate `kept_from` itself.
    let source = files.join(".0123456789abcdef.tmp");
    fs::write(&book, b"%PDF-1.4\nbook\n").unwrap();

    let manifest_path = dir.join("manifest.json");
    let base_manifest = fs::read(&manifest_path).unwrap();
    let write_owed = |owed: manifest::PendingPublish| {
        let mut manifest = manifest::decode_bytes(&base_manifest).unwrap();
        manifest.destination = Some(book.to_string_lossy().into_owned());
        manifest.unsettled = Some(vec![owed]);
        fs::write(&manifest_path, manifest::encode_bytes(&manifest)).unwrap();
    };

    // Temp in another folder is refused even when the record is installed.
    write_owed(manifest::PendingPublish::owed(
        book.to_string_lossy().into_owned(),
        &other.join("Book (original).pdf"),
        KeptCause::OtherProgram,
        Some((&source, "file-v2:1:1:1:1")),
    ));
    copy.refuses_only("book");

    // `kept_from` source in another folder is refused.
    write_owed(manifest::PendingPublish::owed(
        book.to_string_lossy().into_owned(),
        &kept,
        KeptCause::OtherProgram,
        Some((&other.join(".Book.pdf.evb-replaced"), "file-v2:1:1:1:1")),
    ));
    copy.refuses_only("book");

    // `kept_from` source that is a directory (not a regular file or missing) is refused.
    fs::create_dir(&source).unwrap();
    write_owed(manifest::PendingPublish::owed(
        book.to_string_lossy().into_owned(),
        &kept,
        KeptCause::OtherProgram,
        Some((&source, "file-v2:1:1:1:1")),
    ));
    copy.refuses_only("book");
    fs::remove_dir(&source).unwrap();

    // `kept_from` source that is a symlink is refused.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&book, &source).unwrap();
        write_owed(manifest::PendingPublish::owed(
            book.to_string_lossy().into_owned(),
            &kept,
            KeptCause::OtherProgram,
            Some((&source, "file-v2:1:1:1:1")),
        ));
        copy.refuses_only("book");
        fs::remove_file(&source).unwrap();
    }

    // Once both `temp` and `kept_from` are in the same folder and regular or missing, start accepts.
    fs::write(&source, b"%PDF-1.4\nold\n").unwrap();
    write_owed(manifest::PendingPublish::owed(
        book.to_string_lossy().into_owned(),
        &kept,
        KeptCause::OtherProgram,
        Some((&source, "file-v2:1:1:1:1")),
    ));
    assert!(copy.start().unwrap().0.is_empty());
}

/// An unrelated ordinary file in the same folder (or the destination itself, or another document's
/// displaced/kept file) is refused as `kept_from` or `temp` and left untouched, while both long
/// and short displaced names are accepted. A surviving source whose content does not match the
/// recorded content witness is also refused, leaving both record and file alone.
#[test]
fn unrelated_same_folder_file_and_mismatched_source_content_are_refused() {
    use crate::store::kept_notices::{self, KeptCause};
    use crate::store::{publication, witness};
    use sha2::{Digest, Sha256};

    let copy = Copy::new();
    let dir = copy.document("book");
    let files = fs::canonicalize(&copy.base).unwrap().join("files");
    fs::create_dir(&files).unwrap();
    let book = files.join("Book.pdf");
    let kept = files.join("Book (original).pdf");
    let unrelated = files.join("Other.pdf");
    let other_kept = files.join("Other (original).pdf");
    let other_displaced = files.join(".Other.pdf.evb-replaced");
    let displaced = publication::displaced_path(&book);
    let short_digest = witness::hex(&Sha256::digest(b"Book.pdf")[..8]);
    let short_displaced = files.join(format!(".{short_digest}.evb-replaced"));

    let book_bytes = b"%PDF-1.4\nbook\n";
    let unrelated_bytes = b"%PDF-1.4\nunrelated document\n";
    fs::write(&book, book_bytes).unwrap();
    fs::write(&unrelated, unrelated_bytes).unwrap();
    fs::write(&other_kept, b"%PDF-1.4\nother kept\n").unwrap();
    fs::write(&other_displaced, b"%PDF-1.4\nother displaced\n").unwrap();

    let unrelated_witness = witness::file_witness(&unrelated, true).unwrap().unwrap();
    let book_witness = witness::file_witness(&book, true).unwrap().unwrap();
    let dest_text = book.to_string_lossy().into_owned();

    let manifest_path = dir.join("manifest.json");
    let base_manifest = fs::read(&manifest_path).unwrap();
    let write_record = |record: manifest::PendingPublish| {
        let mut manifest = manifest::decode_bytes(&base_manifest).unwrap();
        manifest.destination = Some(dest_text.clone());
        manifest.unsettled = Some(vec![record]);
        fs::write(&manifest_path, manifest::encode_bytes(&manifest)).unwrap();
    };

    // Unrelated ordinary file in the same folder as `kept_from` (even with its exact real witness).
    let bad_from = manifest::PendingPublish::owed(
        dest_text.clone(),
        &kept,
        KeptCause::OtherProgram,
        Some((&unrelated, &unrelated_witness)),
    );
    write_record(bad_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&bad_from, None).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), unrelated_bytes);
    assert!(!kept.exists());

    // Unrelated ordinary file in the same folder as `temp` (with valid `kept_from`, without
    // `kept_from`, and on a non-owed installed record).
    let bad_temp_with_from = manifest::PendingPublish::owed(
        dest_text.clone(),
        &unrelated,
        KeptCause::OtherProgram,
        Some((&displaced, "file-v2:1:1:1:1")),
    );
    write_record(bad_temp_with_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&bad_temp_with_from, None).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), unrelated_bytes);

    let bad_temp_no_from = manifest::PendingPublish::owed(
        dest_text.clone(),
        &unrelated,
        KeptCause::OtherProgram,
        None,
    );
    write_record(bad_temp_no_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&bad_temp_no_from, None).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), unrelated_bytes);

    let bad_installed_temp = manifest::PendingPublish {
        destination: dest_text.clone(),
        temp: Some(unrelated.to_string_lossy().into_owned()),
        ..Default::default()
    }
    .installed();
    write_record(bad_installed_temp.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&bad_installed_temp, None).is_err());
    assert_eq!(fs::read(&unrelated).unwrap(), unrelated_bytes);

    // Destination itself is refused as `kept_from` and as `temp`.
    let dest_as_from = manifest::PendingPublish::owed(
        dest_text.clone(),
        &kept,
        KeptCause::OtherProgram,
        Some((&book, &book_witness)),
    );
    write_record(dest_as_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&dest_as_from, None).is_err());
    assert_eq!(fs::read(&book).unwrap(), book_bytes);

    let dest_as_temp =
        manifest::PendingPublish::owed(dest_text.clone(), &book, KeptCause::OtherProgram, None);
    write_record(dest_as_temp.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&dest_as_temp, None).is_err());
    assert_eq!(fs::read(&book).unwrap(), book_bytes);

    // Another document's kept or displaced file in the same folder is refused.
    let other_kept_temp = manifest::PendingPublish::owed(
        dest_text.clone(),
        &other_kept,
        KeptCause::OtherProgram,
        Some((&displaced, "file-v2:1:1:1:1")),
    );
    write_record(other_kept_temp.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&other_kept_temp, None).is_err());

    let other_displaced_from = manifest::PendingPublish::owed(
        dest_text.clone(),
        &kept,
        KeptCause::OtherProgram,
        Some((&other_displaced, "file-v2:1:1:1:1")),
    );
    write_record(other_displaced_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&other_displaced_from, None).is_err());

    let other_displaced_temp = manifest::PendingPublish::owed(
        dest_text.clone(),
        &other_displaced,
        KeptCause::OtherProgram,
        None,
    );
    write_record(other_displaced_temp.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&other_displaced_temp, None).is_err());

    // A visible kept name without `kept_from` is refused.
    let visible_without_from =
        manifest::PendingPublish::owed(dest_text.clone(), &kept, KeptCause::OtherProgram, None);
    write_record(visible_without_from.clone());
    copy.refuses_only("book");
    assert!(publication::settle(&visible_without_from, None).is_err());

    // Both long and short displaced names are accepted (as hidden `temp` and as `kept_from`).
    for candidate in [&displaced, &short_displaced] {
        write_record(manifest::PendingPublish::owed(
            dest_text.clone(),
            candidate,
            KeptCause::OtherProgram,
            None,
        ));
        assert!(copy.start().unwrap().0.is_empty(), "hidden {candidate:?}");

        write_record(manifest::PendingPublish::owed(
            dest_text.clone(),
            &kept,
            KeptCause::OtherProgram,
            Some((candidate, "file-v2:1:1:1:1")),
        ));
        assert!(copy.start().unwrap().0.is_empty(), "from {candidate:?}");
    }

    // Surviving valid source whose content does not match the recorded content witness:
    // settle refuses, leaving both the unsettled record and the source file untouched.
    let actual_bytes = b"%PDF-1.4\nAAAA\n";
    let expected_other_bytes = b"%PDF-1.4\nBBBB\n";
    fs::write(&displaced, actual_bytes).unwrap();
    let path_fact = witness::path_fact(&displaced).unwrap().unwrap();
    let other_probe = files.join(".probe-other-bytes");
    fs::write(&other_probe, expected_other_bytes).unwrap();
    let other_content =
        witness::content_of_path(&other_probe, expected_other_bytes.len() as u64).unwrap();
    fs::remove_file(&other_probe).unwrap();

    let mismatched = manifest::PendingPublish::owed(
        dest_text.clone(),
        &kept,
        KeptCause::FailedSave,
        Some((&displaced, &format!("{path_fact} {other_content}"))),
    );
    write_record(mismatched.clone());
    kept_notices::begin(&copy.profile);
    let (refused, _) = copy.start().unwrap();
    assert!(
        refused.is_empty(),
        "valid paths pass inspection: {refused:?}"
    );

    let store = Store {
        root: copy.root.clone(),
        refused: refused.into(),
        owner: None,
    };
    let mut opened = DocumentDirectory::open(&store, "book").unwrap();
    assert_eq!(fs::read(&displaced).unwrap(), actual_bytes);
    assert!(!kept.exists());
    assert!(opened.take_kept_originals().is_empty());
    assert!(kept_notices::find(&copy.profile, &book).is_empty());
    assert_eq!(
        opened.snapshot().unsettled.as_deref(),
        Some(std::slice::from_ref(&mismatched)),
        "refused settle must leave the owed record in manifest.unsettled"
    );
}

/// Real-start coverage for owed kept-original receipts when the hidden source's metadata changes,
/// when its content differs (or has no content witness), when a leftover receipt stays across open
/// and Save, and when the visible copy is already present alongside a new hidden file of the same name.
#[test]
fn owed_receipt_handles_changed_source_metadata_content_mismatch_and_reused_hidden_name() {
    use crate::store::directory::{
        Change, Init, Mutation, MutationResult, Name, SaveOptions, SaveResult,
    };
    use crate::store::kept_notices::{self, KeptCause};
    use crate::store::{publication, witness};
    use std::time::{Duration, SystemTime};

    let original = b"%PDF-1.4\noriginal version bytes\n";
    let earlier_copy = b"%PDF-1.4\nearlier displaced copy\n";
    let edit_a = b"% edit a\n";
    let edit_b = b"% edit b\n";
    let edited_a: Vec<u8> = [original.as_slice(), edit_a.as_slice()].concat();
    let edited_ab: Vec<u8> = [edited_a.as_slice(), edit_b.as_slice()].concat();

    // Produces a real owed receipt in `manifest.unsettled` with `manifest.pending_publish == None`:
    // preflight `keep_displaced` records the owed move while the notice list is blocked, either cut
    // right before the move (`after_move = false`) or finished alongside a completed Save (`true`).
    let make_cut = |after_move: bool| {
        let copy = Copy::new();
        let list = kept_notices::path(&copy.profile);
        kept_notices::begin(&copy.profile);
        fs::create_dir_all(copy.root.join("documents")).unwrap();
        let files = copy.base.join("files");
        fs::create_dir(&files).unwrap();
        let book = files.join("Book.pdf");
        fs::write(&book, original).unwrap();
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut document = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        document
            .mutate(None, Mutation::new(Change::Append(edit_a)))
            .unwrap();
        let state = document.state();
        let book = PathBuf::from(state.destination.clone().unwrap());
        let kept = book.with_file_name("Book (original).pdf");
        let displaced = publication::displaced_path(&book);
        fs::write(&displaced, earlier_copy).unwrap();

        fs::create_dir(&list).unwrap();
        let dir = copy.root.join("documents/book");
        let at_the_cut = copy.base.join("cut");
        if !after_move {
            let (from, to) = (dir.clone(), at_the_cut.clone());
            hooks::on("kept-listed", move || {
                fs::create_dir(&to)?;
                for name in fsio::list(&from)? {
                    fs::copy(from.join(&name), to.join(&name))?;
                }
                Err(io::Error::other(crate::store::drill::Forced))
            });
        }
        let saved = document.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        drop(document);
        if !after_move {
            assert!(saved.is_err());
            assert!(!kept.exists());
            fs::remove_dir_all(&dir).unwrap();
            fs::rename(&at_the_cut, &dir).unwrap();
        } else {
            assert!(
                matches!(
                    saved,
                    Ok(SaveResult::Saved {
                        acknowledgment_error: None,
                        ..
                    })
                ),
                "{saved:?}"
            );
            assert_eq!(fs::read(&kept).unwrap(), earlier_copy);
            assert!(!displaced.exists());
        }
        let manifest =
            manifest::decode_bytes(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        assert!(
            manifest.pending_publish.is_none(),
            "owed receipt must be the sole unsettled record"
        );
        assert_eq!(manifest.unsettled.as_ref().map(Vec::len), Some(1));
        fs::remove_dir(&list).unwrap();
        (copy, book, kept, displaced)
    };

    // 1. Only the hidden source's timestamp changed (content unchanged): moved once, one notice,
    // and receipt retired.
    {
        let (copy, book, kept, displaced) = make_cut(false);
        let manifest_path = copy.root.join("documents/book/manifest.json");
        let before_manifest = manifest::decode_bytes(&fs::read(&manifest_path).unwrap()).unwrap();
        let owed = &before_manifest.unsettled.as_ref().unwrap()[0];
        let recorded_witness = owed.kept_from().unwrap().1.to_owned();

        let earlier = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&displaced)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        assert!(
            !witness::same(
                witness::path_fact(&displaced).unwrap().as_deref(),
                Some(&recorded_witness),
            ),
            "mtime shift must invalidate metadata-only witness match"
        );

        kept_notices::begin(&copy.profile);
        let (refused, _) = copy.start().unwrap();
        assert!(refused.is_empty(), "{refused:?}");
        let store = Store {
            root: copy.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let mut opened = DocumentDirectory::open(&store, "book").unwrap();
        let len = opened.state().current.unwrap().length;
        assert_eq!(opened.read(0, len).unwrap(), edited_a);
        assert!(!displaced.exists(), "hidden source must have been moved");
        assert_eq!(fs::read(&kept).unwrap(), earlier_copy);
        assert!(opened.snapshot().unsettled.is_none());
        let said = opened.take_kept_originals();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].kept, kept);
        assert_eq!(said[0].cause, KeptCause::FailedSave);
        let listed = kept_notices::find(&copy.profile, &book);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].kept, kept);

        drop(opened);
        let (refused_again, _) = copy.start().unwrap();
        assert!(refused_again.is_empty());
        let store_again = Store {
            root: copy.root.clone(),
            refused: refused_again.into(),
            owner: None,
        };
        let mut reopened = DocumentDirectory::open(&store_again, "book").unwrap();
        assert!(reopened.take_kept_originals().is_empty());
    }

    // 2. Hidden source differs in metadata and content (and also when no content witness is stored):
    // both files and the receipt stay, and the document still opens and saves normally.
    for strip_content in [false, true] {
        let (copy, book, kept, displaced) = make_cut(false);
        let different = b"%PDF-1.4\ncompletely different bytes\n";
        fs::write(&displaced, different).unwrap();
        let manifest_path = copy.root.join("documents/book/manifest.json");
        let mut before_manifest =
            manifest::decode_bytes(&fs::read(&manifest_path).unwrap()).unwrap();
        if strip_content {
            let owed = &mut before_manifest.unsettled.as_mut().unwrap()[0];
            let (from_path, from_witness) = owed.kept_from().unwrap();
            let meta_only = from_witness
                .split(' ')
                .find(|part| part.starts_with("file-v2:"))
                .unwrap()
                .to_owned();
            let from_path = PathBuf::from(from_path);
            let cause = owed.kept_cause();
            *owed = manifest::PendingPublish::owed(
                owed.destination.clone(),
                &kept,
                cause,
                Some((&from_path, &meta_only)),
            );
            fs::write(&manifest_path, manifest::encode_bytes(&before_manifest)).unwrap();
        }
        let expected_unsettled = before_manifest.unsettled.clone();

        kept_notices::begin(&copy.profile);
        let (refused, _) = copy.start().unwrap();
        assert!(refused.is_empty(), "strip_content={strip_content}");
        let store = Store {
            root: copy.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let mut opened = DocumentDirectory::open(&store, "book").unwrap();
        let len = opened.state().current.unwrap().length;
        assert_eq!(opened.read(0, len).unwrap(), edited_a);
        assert_eq!(fs::read(&book).unwrap(), original);
        assert_eq!(fs::read(&displaced).unwrap(), different);
        assert!(!kept.exists(), "strip_content={strip_content}");
        assert!(opened.take_kept_originals().is_empty());
        assert!(kept_notices::find(&copy.profile, &book).is_empty());
        assert_eq!(
            opened.snapshot().unsettled,
            expected_unsettled,
            "strip_content={strip_content}: receipt must remain deferred"
        );

        // The document with the leftover owed receipt still mutates and saves normally.
        let before_edit = opened.state().current.map(|current| current.id);
        let mutated = opened
            .mutate(before_edit, Mutation::new(Change::Append(edit_b)))
            .unwrap();
        assert!(
            matches!(mutated, MutationResult::Committed(_)),
            "strip_content={strip_content}: {mutated:?}"
        );
        let state = opened.state();
        let saved = opened
            .save(SaveOptions {
                expected: state.current.map(|current| current.id),
                byte_revision: Some(state.byte_revision),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(
            matches!(
                saved,
                SaveResult::Saved {
                    acknowledgment_error: None,
                    ..
                }
            ),
            "strip_content={strip_content}: {saved:?}"
        );
        assert!(!opened.state().dirty, "strip_content={strip_content}");
        assert_eq!(fs::read(&book).unwrap(), edited_ab);
    }

    // 3. Visible copy is already there from the finished move, and a new hidden file later appeared
    // under the same hidden name: visible copy settles first, notice is written, receipt retires,
    // and the new hidden file stays untouched.
    {
        let (copy, book, kept, displaced) = make_cut(true);
        let newer_hidden = b"%PDF-1.4\nnewer hidden file\n";
        fs::write(&displaced, newer_hidden).unwrap();
        let earlier = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&kept)
            .unwrap()
            .set_modified(earlier)
            .unwrap();

        kept_notices::begin(&copy.profile);
        let (refused, _) = copy.start().unwrap();
        assert!(refused.is_empty(), "{refused:?}");
        let store = Store {
            root: copy.root.clone(),
            refused: refused.into(),
            owner: None,
        };
        let mut opened = DocumentDirectory::open(&store, "book").unwrap();
        assert!(!opened.state().dirty);
        assert_eq!(fs::read(&book).unwrap(), edited_a);
        assert_eq!(fs::read(&kept).unwrap(), earlier_copy);
        assert_eq!(
            fs::read(&displaced).unwrap(),
            newer_hidden,
            "new hidden file under the reused name must stay untouched"
        );
        assert!(opened.snapshot().unsettled.is_none());
        let said = opened.take_kept_originals();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].kept, kept);
        assert_eq!(said[0].cause, KeptCause::FailedSave);
        let listed = kept_notices::find(&copy.profile, &book);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].kept, kept);
    }

    // 4. Interrupted link-then-unlink move (hardlink alias at `displaced` pointing to `kept`):
    // approved content check authorizes removing the hidden alias while keeping `kept`.
    {
        let (copy, book, kept, displaced) = make_cut(true);
        if fs::hard_link(&kept, &displaced).is_ok() {
            kept_notices::begin(&copy.profile);
            let (refused, _) = copy.start().unwrap();
            assert!(refused.is_empty(), "{refused:?}");
            let store = Store {
                root: copy.root.clone(),
                refused: refused.into(),
                owner: None,
            };
            let mut opened = DocumentDirectory::open(&store, "book").unwrap();
            assert!(!opened.state().dirty);
            assert!(
                !displaced.exists(),
                "hardlinked hidden alias must be removed"
            );
            assert_eq!(fs::read(&kept).unwrap(), earlier_copy);
            assert!(opened.snapshot().unsettled.is_none());
            let said = opened.take_kept_originals();
            assert_eq!(said.len(), 1, "{said:?}");
            assert_eq!(said[0].kept, kept);
            assert_eq!(said[0].cause, KeptCause::FailedSave);
            let listed = kept_notices::find(&copy.profile, &book);
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].kept, kept);
        }
    }
}

/// Linked-source cleanup holds the visible kept name across content approval and rechecks file identity
/// directly before removing the hidden link: a competing in-app Save As or replacement during approval
/// leaves both the hidden source and the owed receipt intact.
#[test]
fn linked_owed_cleanup_holds_visible_name_and_keeps_source_if_replaced() {
    use crate::store::directory::{Change, Init, Mutation, Name, SaveOptions, SaveResult, Source};
    use crate::store::kept_notices::{self, KeptCause};
    use crate::store::{lease, publication};
    use std::sync::mpsc;
    use std::time::Duration;

    let original = b"%PDF-1.4\noriginal version bytes\n";
    let earlier_copy = b"%PDF-1.4\nearlier displaced copy\n";
    let edit_a = b"% edit a\n";
    let other_bytes = b"%PDF-1.4\nsecond writer bytes\n";

    let make_linked_cut = || {
        let copy = Copy::new();
        let list = kept_notices::path(&copy.profile);
        kept_notices::begin(&copy.profile);
        fs::create_dir_all(copy.root.join("documents")).unwrap();
        let files = copy.base.join("files");
        fs::create_dir(&files).unwrap();
        let book = files.join("Book.pdf");
        fs::write(&book, original).unwrap();
        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut document = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        document
            .mutate(None, Mutation::new(Change::Append(edit_a)))
            .unwrap();
        let state = document.state();
        let book = PathBuf::from(state.destination.clone().unwrap());
        let kept = book.with_file_name("Book (original).pdf");
        let displaced = publication::displaced_path(&book);
        fs::write(&displaced, earlier_copy).unwrap();

        fs::create_dir(&list).unwrap();
        let saved = document.save(SaveOptions {
            expected: state.current.map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        assert!(
            matches!(
                saved,
                Ok(SaveResult::Saved {
                    acknowledgment_error: None,
                    ..
                })
            ),
            "{saved:?}"
        );
        drop(document);
        fs::remove_dir(&list).unwrap();
        let linked = fs::hard_link(&kept, &displaced).is_ok();
        (copy, store, book, kept, displaced, linked)
    };

    // 1. A second in-app writer is running Save As onto the visible kept name while recovery runs:
    // without the sibling lock, recovery approves `displaced` during the replacement and deletes the
    // last link to `earlier_copy`; with the lock, recovery defers and preserves `displaced` and the receipt.
    {
        let (copy, store, book, kept, displaced, linked) = make_linked_cut();
        if !linked {
            return;
        }
        let mut other_doc = DocumentDirectory::create(
            &store,
            Name::File("Other.pdf"),
            Some("other".into()),
            Init::Source {
                source: Source::Bytes(other_bytes),
                imported: true,
                open_only: false,
                destination: None,
            },
        )
        .unwrap();
        let other_state = other_doc.state();

        let (staged_tx, staged_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let kept_for_writer = kept.clone();
        let profile_for_writer = copy.profile.clone();
        let writer = std::thread::spawn(move || {
            kept_notices::begin(&profile_for_writer);
            hooks::on("s3-staged", move || {
                let _ = staged_tx.send(());
                let _ = resume_rx.recv();
                Ok(())
            });
            let result = other_doc.save(SaveOptions {
                expected: other_state.current.map(|current| current.id),
                byte_revision: Some(other_state.byte_revision),
                save_as: Some(&kept_for_writer),
                save_as_expected: publication::Expected::Any,
                ..SaveOptions::default()
            });
            hooks::clear();
            let _ = done_tx.send(());
            result
        });

        staged_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("second writer should hold kept destination lock at s3-staged");

        // If recovery entered content approval without locking `kept`, let the second writer finish
        // replacing `kept` right during `clock-wait` before recovery unlinks `displaced`.
        let resume_in_hook = resume_tx.clone();
        let done_rx = std::sync::Mutex::new(Some(done_rx));
        hooks::on("clock-wait", move || {
            let _ = resume_in_hook.send(());
            if let Some(rx) = done_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            Ok(())
        });

        kept_notices::begin(&copy.profile);
        let opened = DocumentDirectory::open(&store, "book").unwrap();
        hooks::clear();

        let _ = resume_tx.send(());
        let writer_saved = writer.join().unwrap().unwrap();
        assert!(
            matches!(
                writer_saved,
                SaveResult::Saved {
                    acknowledgment_error: None,
                    ..
                }
            ),
            "{writer_saved:?}"
        );

        assert_eq!(fs::read(&kept).unwrap(), other_bytes);
        assert_eq!(
            fs::read(&displaced).unwrap(),
            earlier_copy,
            "hidden link to the earlier version must not be deleted while another writer replaced kept"
        );
        assert_eq!(
            opened.snapshot().unsettled.as_ref().map(Vec::len),
            Some(1),
            "owed receipt must stay deferred while kept is busy"
        );
        assert!(kept_notices::find(&copy.profile, &book).is_empty());
        drop(opened);

        // Once the competing Save As has finished, the next open recovers `displaced` beside `kept`.
        let mut reopened = DocumentDirectory::open(&store, "book").unwrap();
        let kept_2 = book.with_file_name("Book (original 2).pdf");
        assert!(!displaced.exists());
        assert_eq!(fs::read(&kept).unwrap(), other_bytes);
        assert_eq!(fs::read(&kept_2).unwrap(), earlier_copy);
        assert!(reopened.snapshot().unsettled.is_none());
        let said = reopened.take_kept_originals();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].kept, kept_2);
        assert_eq!(said[0].cause, KeptCause::FailedSave);
    }

    // 2. While recovery holds the visible kept name during content approval, another thread in the
    // same app sees `kept` as busy.
    {
        let (copy, store, book, kept, displaced, linked) = make_linked_cut();
        if !linked {
            return;
        }
        let kept_for_probe = kept.clone();
        let saw_busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_busy_hook = saw_busy.clone();
        hooks::on("clock-wait", move || {
            let path = kept_for_probe.clone();
            let busy = std::thread::spawn(move || {
                lease::beside(&path)
                    .is_err_and(|error| error.kind() == io::ErrorKind::AlreadyExists)
            })
            .join()
            .unwrap();
            saw_busy_hook.store(busy, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });

        kept_notices::begin(&copy.profile);
        let opened = DocumentDirectory::open(&store, "book").unwrap();
        hooks::clear();
        assert!(
            saw_busy.load(std::sync::atomic::Ordering::SeqCst),
            "visible kept name must be locked across content approval"
        );
        assert!(!displaced.exists());
        assert_eq!(fs::read(&kept).unwrap(), earlier_copy);
        assert!(opened.snapshot().unsettled.is_none());
        assert_eq!(kept_notices::find(&copy.profile, &book).len(), 1);
    }

    // 3. Replacing `kept` directly during `is_proved_same_file` (1st `clock-wait`), during
    // `witness::holds` (3rd `clock-wait`), or right after `kept-synced` fails the same-file recheck
    // before `remove_on_drive`, leaving `displaced`, the receipt, and no notice.
    for (label, hook, trigger_on) in [
        ("same-file-check", "clock-wait", 1usize),
        ("content-approval", "clock-wait", 3usize),
        ("after-expect", "kept-synced", 1usize),
    ] {
        let (copy, store, book, kept, displaced, linked) = make_linked_cut();
        if !linked {
            return;
        }
        let kept_for_hook = kept.clone();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_hook = seen.clone();
        hooks::on(hook, move || {
            if seen_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == trigger_on {
                fs::remove_file(&kept_for_hook)?;
                fs::write(&kept_for_hook, other_bytes)?;
            }
            Ok(())
        });

        kept_notices::begin(&copy.profile);
        let opened = DocumentDirectory::open(&store, "book").unwrap();
        hooks::clear();
        assert!(
            seen.load(std::sync::atomic::Ordering::SeqCst) >= trigger_on,
            "case={label}: expected hook {hook} to fire at least {trigger_on} times"
        );

        assert_eq!(fs::read(&kept).unwrap(), other_bytes, "case={label}");
        assert_eq!(
            fs::read(&displaced).unwrap(),
            earlier_copy,
            "case={label}: hidden link must survive when kept was replaced before unlink"
        );
        assert_eq!(
            opened.snapshot().unsettled.as_ref().map(Vec::len),
            Some(1),
            "case={label}: receipt must stay deferred"
        );
        assert!(
            kept_notices::find(&copy.profile, &book).is_empty(),
            "case={label}: notice must not remain when kept no longer links to source"
        );
        drop(opened);

        let mut reopened = DocumentDirectory::open(&store, "book").unwrap();
        let kept_2 = book.with_file_name("Book (original 2).pdf");
        assert!(!displaced.exists(), "case={label}");
        assert_eq!(fs::read(&kept).unwrap(), other_bytes, "case={label}");
        assert_eq!(fs::read(&kept_2).unwrap(), earlier_copy, "case={label}");
        assert!(reopened.snapshot().unsettled.is_none(), "case={label}");
        let said = reopened.take_kept_originals();
        assert_eq!(said.len(), 1, "case={label}: {said:?}");
        assert_eq!(said[0].kept, kept_2, "case={label}");
    }
}

/// A valid owed receipt whose visible recovery name has become a directory or a symlink must not
/// cause startup inspection to refuse the whole document: the document still opens and saves
/// normally, nothing at the recovery name is followed or overwritten, and the receipt stays
/// deferred until the obstruction is cleared.
#[test]
fn obstructed_visible_name_on_owed_receipt_opens_document_and_defers_receipt() {
    use crate::store::directory::{Change, Init, Mutation, Name, SaveOptions, SaveResult};
    use crate::store::kept_notices::{self, KeptCause};
    use crate::store::manifest::PendingPublish;

    #[derive(Clone, Copy)]
    enum Obstruction {
        Dir,
        #[cfg(unix)]
        SymlinkToDest,
        #[cfg(unix)]
        SymlinkToSource,
        #[cfg(unix)]
        DanglingSymlink,
    }

    let cases: &[(&str, Obstruction, bool)] = &[
        ("dir-with-witness", Obstruction::Dir, true),
        ("dir-without-witness", Obstruction::Dir, false),
        #[cfg(unix)]
        (
            "symlink-dest-with-witness",
            Obstruction::SymlinkToDest,
            true,
        ),
        #[cfg(unix)]
        (
            "symlink-dest-without-witness",
            Obstruction::SymlinkToDest,
            false,
        ),
        #[cfg(unix)]
        (
            "symlink-source-with-witness",
            Obstruction::SymlinkToSource,
            true,
        ),
        #[cfg(unix)]
        (
            "symlink-source-without-witness",
            Obstruction::SymlinkToSource,
            false,
        ),
        #[cfg(unix)]
        ("dangling-symlink", Obstruction::DanglingSymlink, true),
    ];

    let original_bytes = b"%PDF-1.7\noriginal-doc\n";
    let earlier_bytes = b"%PDF-1.7\nearlier-kept-copy\n";
    let edit_a = b"%%edit-a\n";
    let edit_b = b"%%edit-b\n";
    let sentinel_bytes = b"must-stay-untouched";

    for &(label, kind, with_content) in cases {
        let copy = Copy::new();
        fs::create_dir_all(copy.root.join("documents")).unwrap();
        let files = copy.base.join("files");
        fs::create_dir_all(&files).unwrap();
        let book = fsio::resolve_destination(&files.join("Book.pdf")).unwrap();
        fs::write(&book, original_bytes).unwrap();
        let kept = book.with_file_name("Book (original).pdf");
        let displaced = book.with_file_name(".0123456789abcdef.tmp");

        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut doc = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        let expected = doc.state().current.map(|current| current.id);
        doc.mutate(expected, Mutation::new(Change::Append(edit_a)))
            .unwrap();
        drop(doc);

        fs::write(&displaced, earlier_bytes).unwrap();
        let from_witness = witness::file_witness(&displaced, with_content)
            .unwrap()
            .unwrap();
        let record_path = copy.root.join("documents/book/manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&record_path).unwrap()).unwrap();
        manifest.unsettled = Some(vec![PendingPublish::owed(
            book.to_string_lossy().into_owned(),
            &kept,
            KeptCause::FailedSave,
            Some((&displaced, &from_witness)),
        )]);
        fs::write(&record_path, manifest::encode_bytes(&manifest)).unwrap();

        let sentinel = kept.join("keep.txt");
        match kind {
            Obstruction::Dir => {
                fs::create_dir(&kept).unwrap();
                fs::write(&sentinel, sentinel_bytes).unwrap();
            }
            #[cfg(unix)]
            Obstruction::SymlinkToDest => std::os::unix::fs::symlink(&book, &kept).unwrap(),
            #[cfg(unix)]
            Obstruction::SymlinkToSource => std::os::unix::fs::symlink(&displaced, &kept).unwrap(),
            #[cfg(unix)]
            Obstruction::DanglingSymlink => {
                std::os::unix::fs::symlink(book.with_file_name("missing.pdf"), &kept).unwrap()
            }
        }

        kept_notices::begin(&copy.profile);
        let prepared = copy.prepare(None).unwrap();
        assert!(
            prepared.refused.is_empty(),
            "case={label}: obstructed visible recovery name must not refuse the document: {:?}",
            prepared.refused
        );
        let store = Store {
            root: copy.root.clone(),
            refused: prepared.refused.into(),
            owner: None,
        };
        let mut opened = DocumentDirectory::open(&store, "book").unwrap();
        assert!(opened.state().dirty, "case={label}");
        assert_eq!(
            opened.snapshot().unsettled.as_ref().map(Vec::len),
            Some(1),
            "case={label}: owed receipt must remain deferred"
        );
        assert!(opened.take_kept_originals().is_empty(), "case={label}");
        assert_eq!(
            fs::read(&displaced).unwrap(),
            earlier_bytes,
            "case={label}: hidden source must stay untouched"
        );
        assert_eq!(
            fs::read(&book).unwrap(),
            original_bytes,
            "case={label}: destination must stay untouched"
        );
        match kind {
            Obstruction::Dir => {
                assert!(kept.symlink_metadata().unwrap().is_dir(), "case={label}");
                assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes, "case={label}");
            }
            #[cfg(unix)]
            Obstruction::SymlinkToDest
            | Obstruction::SymlinkToSource
            | Obstruction::DanglingSymlink => {
                assert!(
                    kept.symlink_metadata().unwrap().file_type().is_symlink(),
                    "case={label}"
                );
            }
        }

        // The opened document can still be mutated and saved normally.
        let expected = opened.state().current.map(|current| current.id);
        let saved = opened
            .save(SaveOptions {
                expected,
                commit: Some(Mutation::new(Change::Append(edit_b))),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(
            matches!(saved, SaveResult::Saved { .. }),
            "case={label}: save failed: {saved:?}"
        );
        assert_eq!(
            fs::read(&book).unwrap(),
            [original_bytes.as_slice(), edit_a, edit_b].concat(),
            "case={label}"
        );
        assert_eq!(
            fs::read(&displaced).unwrap(),
            earlier_bytes,
            "case={label}: save must leave hidden source untouched while obstructed"
        );
        drop(opened);

        // Once the obstruction is removed, the next open settles the deferred owed receipt cleanly.
        match kind {
            Obstruction::Dir => fs::remove_dir_all(&kept).unwrap(),
            #[cfg(unix)]
            _ => fs::remove_file(&kept).unwrap(),
        }
        let mut recovered = DocumentDirectory::open(&store, "book").unwrap();
        assert!(recovered.snapshot().unsettled.is_none(), "case={label}");
        assert!(!displaced.exists(), "case={label}");
        assert_eq!(fs::read(&kept).unwrap(), earlier_bytes, "case={label}");
        let said = recovered.take_kept_originals();
        assert_eq!(said.len(), 1, "case={label}: {said:?}");
        assert_eq!(said[0].kept, kept, "case={label}");
        assert_eq!(said[0].cause, KeptCause::FailedSave, "case={label}");
    }

    // Real checkpoint claim and leftover clean-up on a CLEAN saved document whose owed visible
    // recovery name is obstructed by a folder: Start 1 keeps the directory and hidden version
    // without offering a tab while removing an ordinary clean settled directory; after the folder
    // is removed, Start 2 recovers and announces the version and removes the directory.
    {
        let copy = Copy::new();
        fs::create_dir_all(copy.root.join("documents")).unwrap();
        let files = copy.base.join("files");
        fs::create_dir_all(&files).unwrap();
        let book = fsio::resolve_destination(&files.join("Book.pdf")).unwrap();
        let other = fsio::resolve_destination(&files.join("Other.pdf")).unwrap();
        fs::write(&book, original_bytes).unwrap();
        fs::write(&other, original_bytes).unwrap();
        let kept = book.with_file_name("Book (original).pdf");
        let displaced = book.with_file_name(".0123456789abcdef.tmp");

        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut doc = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        let expected = doc.state().current.map(|current| current.id);
        let saved = doc
            .save(SaveOptions {
                expected,
                commit: Some(Mutation::new(Change::Append(edit_a))),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(matches!(saved, SaveResult::Saved { .. }), "{saved:?}");
        assert!(!doc.state().dirty);
        drop(doc);

        let mut clean = DocumentDirectory::create(
            &store,
            Name::File("Other.pdf"),
            Some("clean".into()),
            Init::Destination(&other),
        )
        .unwrap();
        let expected = clean.state().current.map(|current| current.id);
        let saved = clean
            .save(SaveOptions {
                expected,
                commit: Some(Mutation::new(Change::Append(edit_a))),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(matches!(saved, SaveResult::Saved { .. }), "{saved:?}");
        assert!(!clean.state().dirty);
        drop(clean);

        fs::write(&displaced, earlier_bytes).unwrap();
        let from_witness = witness::file_witness(&displaced, true).unwrap().unwrap();
        let record_path = copy.root.join("documents/book/manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&record_path).unwrap()).unwrap();
        manifest.unsettled = Some(vec![PendingPublish::owed(
            book.to_string_lossy().into_owned(),
            &kept,
            KeptCause::FailedSave,
            Some((&displaced, &from_witness)),
        )]);
        assert!(!manifest.is_dirty(), "owed receipt must not make doc dirty");
        assert!(!manifest.is_settled());
        fs::write(&record_path, manifest::encode_bytes(&manifest)).unwrap();
        assert!(
            !crate::workspace::checkpoint::holds_unsaved_work(&copy.root, "book"),
            "clean document with owed receipt must not count as unsaved work"
        );

        let sentinel = kept.join("keep.txt");
        fs::create_dir(&kept).unwrap();
        fs::write(&sentinel, sentinel_bytes).unwrap();

        kept_notices::begin(&copy.profile);
        {
            let prepared = copy.prepare(None).unwrap();
            assert!(prepared.refused.is_empty(), "{:?}", prepared.refused);
            let cps = checkpoints(&copy, prepared.refused);
            let claim = cps.plan_claim().unwrap();
            cps.remove_leftovers();
            assert!(claim.windows.is_empty(), "clean doc must not open a tab");
            assert!(claim.kept_originals.is_empty());
            assert!(kept_notices::find(&copy.profile, &book).is_empty());
            assert!(
                record_path.is_file(),
                "clean unsettled directory must survive startup cleanup"
            );
            assert!(
                !copy.root.join("documents/clean").exists(),
                "ordinary clean settled directory must still be removed"
            );
            DocumentDirectory::remove_leftover(&cps.store, "book").unwrap();
            assert!(record_path.is_file());
            assert_eq!(fs::read(&displaced).unwrap(), earlier_bytes);
            assert!(kept.symlink_metadata().unwrap().is_dir());
            assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes);
        }

        fs::remove_dir_all(&kept).unwrap();
        {
            let prepared = copy.prepare(None).unwrap();
            assert!(prepared.refused.is_empty(), "{:?}", prepared.refused);
            let cps = checkpoints(&copy, prepared.refused);
            let claim = cps.plan_claim().unwrap();
            cps.remove_leftovers();
            assert!(claim.windows.is_empty(), "clean doc must not open a tab");
            assert!(
                !copy.root.join("documents/book").exists(),
                "settled clean directory must be removed once owed receipt settles"
            );
            assert!(!displaced.exists());
            assert_eq!(fs::read(&kept).unwrap(), earlier_bytes);
            assert_eq!(
                fs::read(&book).unwrap(),
                [original_bytes.as_slice(), edit_a].concat()
            );
            assert_eq!(claim.kept_originals.len(), 1, "{:?}", claim.kept_originals);
            assert_eq!(claim.kept_originals[0].kept, kept);
            assert_eq!(claim.kept_originals[0].cause, KeptCause::FailedSave);
            let listed = kept_notices::find(&copy.profile, &book);
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].kept, kept);
            assert_eq!(listed[0].cause, KeptCause::FailedSave);
        }

        // Unreadable manifest must also stay under `remove_leftover` even without `leaves_alone`.
        fs::create_dir_all(copy.root.join("documents/corrupt")).unwrap();
        fs::write(copy.root.join("documents/corrupt/manifest.json"), b"{").unwrap();
        DocumentDirectory::remove_leftover(&store, "corrupt").unwrap();
        assert!(copy.root.join("documents/corrupt/manifest.json").is_file());
    }
}

/// When an owed hidden source stalls while the document's destination answers, startup finishes in
/// bounded time, defers only that receipt, and opens the document cleanly; a healthy receipt (also
/// when either the hidden source or the visible copy is missing) settles as before.
#[test]
fn stalled_owed_source_defers_in_bounded_time_while_missing_or_healthy_settles() {
    use crate::store::directory::{Change, Init, Mutation, Name};
    use crate::store::kept_notices::{self, KeptCause};
    use crate::store::manifest::PendingPublish;
    use crate::store::publication;
    use crate::store::reach::drills::{Dead, next_start};

    let original_bytes = b"%PDF-1.7\noriginal-doc\n";
    let earlier_bytes = b"%PDF-1.7\nearlier-kept-copy\n";
    let edit_a = b"%%edit-a\n";

    let setup_owed = |create_source: bool, create_visible: bool| {
        let copy = Copy::new();
        fs::create_dir_all(copy.root.join("documents")).unwrap();
        let files = copy.base.join("files");
        fs::create_dir_all(&files).unwrap();
        let book = fsio::resolve_destination(&files.join("Book.pdf")).unwrap();
        fs::write(&book, original_bytes).unwrap();
        let kept = book.with_file_name("Book (original).pdf");
        let displaced = publication::displaced_path(&book);

        let store = Store {
            root: copy.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let mut doc = DocumentDirectory::create(
            &store,
            Name::File("Book.pdf"),
            Some("book".into()),
            Init::Destination(&book),
        )
        .unwrap();
        let expected = doc.state().current.map(|current| current.id);
        doc.mutate(expected, Mutation::new(Change::Append(edit_a)))
            .unwrap();
        drop(doc);

        fs::write(&displaced, earlier_bytes).unwrap();
        let from_witness = witness::file_witness(&displaced, true).unwrap().unwrap();
        if create_visible {
            fs::write(&kept, earlier_bytes).unwrap();
        }
        if !create_source {
            fs::remove_file(&displaced).unwrap();
        }

        let record_path = copy.root.join("documents/book/manifest.json");
        let mut manifest = manifest::decode_bytes(&fs::read(&record_path).unwrap()).unwrap();
        manifest.unsettled = Some(vec![PendingPublish::owed(
            book.to_string_lossy().into_owned(),
            &kept,
            KeptCause::FailedSave,
            Some((&displaced, &from_witness)),
        )]);
        fs::write(&record_path, manifest::encode_bytes(&manifest)).unwrap();
        (copy, book, kept, displaced)
    };

    // 1. Stalled hidden source (metadata stall OR read-only stall) while destination answers.
    for (label, read_only) in [("look-stall", false), ("read-stall", true)] {
        let (copy, book, kept, displaced) = setup_owed(true, false);
        let dead = if read_only {
            Dead::in_reads(&displaced)
        } else {
            Dead::new(&displaced)
        };

        kept_notices::begin(&copy.profile);
        let since = Instant::now();
        let prepared = copy.prepare(None).unwrap();
        // chance-ok: the limit is what is tested, and one silent owed source costs only one wait
        assert!(
            since.elapsed() < Duration::from_secs(20),
            "case={label}: startup must finish in bounded time"
        );
        assert!(
            prepared.refused.is_empty(),
            "case={label}: {:?}",
            prepared.refused
        );
        let store = Store {
            root: copy.root.clone(),
            refused: prepared.refused.into(),
            owner: None,
        };
        assert!(
            !store.waits_for_drive("book"),
            "case={label}: document with answering destination must open"
        );
        assert!(
            crate::store::reach::is_known_silent(&displaced),
            "case={label}: stalled hidden source must be marked silent"
        );
        assert!(
            !crate::store::reach::is_known_silent(&book),
            "case={label}: answering destination must stay healthy"
        );

        let mut opened = store
            .on_drive("book", |s| DocumentDirectory::open(s, "book"))
            .unwrap();
        assert!(opened.state().dirty, "case={label}");
        assert_eq!(
            opened.snapshot().unsettled.as_ref().map(Vec::len),
            Some(1),
            "case={label}: owed receipt must stay deferred while hidden source is silent"
        );
        assert!(opened.take_kept_originals().is_empty(), "case={label}");
        assert!(displaced.exists(), "case={label}");
        assert!(!kept.exists(), "case={label}");
        drop(opened);

        dead.answer();
        next_start(&displaced);
        let mut recovered = DocumentDirectory::open(&store, "book").unwrap();
        assert!(recovered.snapshot().unsettled.is_none(), "case={label}");
        assert!(!displaced.exists(), "case={label}");
        assert_eq!(fs::read(&kept).unwrap(), earlier_bytes, "case={label}");
        let said = recovered.take_kept_originals();
        assert_eq!(said.len(), 1, "case={label}: {said:?}");
        assert_eq!(said[0].kept, kept, "case={label}");
    }

    // 2. Guard: missing hidden source (completed move) and missing visible copy (cut before move)
    // are both healthy and settle immediately without being marked silent.
    for (label, create_source, create_visible) in [
        ("missing-visible", true, false),
        ("missing-source", false, true),
    ] {
        let (copy, _book, kept, displaced) = setup_owed(create_source, create_visible);
        kept_notices::begin(&copy.profile);
        let prepared = copy.prepare(None).unwrap();
        assert!(
            prepared.refused.is_empty(),
            "case={label}: {:?}",
            prepared.refused
        );
        let store = Store {
            root: copy.root.clone(),
            refused: prepared.refused.into(),
            owner: None,
        };
        assert!(
            !crate::store::reach::is_known_silent(&displaced),
            "case={label}: missing or healthy source must never be marked silent"
        );
        assert!(
            !crate::store::reach::is_known_silent(&kept),
            "case={label}: missing or healthy visible copy must never be marked silent"
        );
        let mut opened = store
            .on_drive("book", |s| DocumentDirectory::open(s, "book"))
            .unwrap();
        assert!(opened.snapshot().unsettled.is_none(), "case={label}");
        assert!(!displaced.exists(), "case={label}");
        assert_eq!(fs::read(&kept).unwrap(), earlier_bytes, "case={label}");
        let said = opened.take_kept_originals();
        assert_eq!(said.len(), 1, "case={label}: {said:?}");
        assert_eq!(said[0].kept, kept, "case={label}");
    }
}
