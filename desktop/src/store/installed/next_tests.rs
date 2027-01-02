use super::{Chosen, inspection, next::*, prepare_in, resolve, tests::kill_child_at};
use crate::{
    output::{Cut, Recovered},
    pilot_edit::{PilotEdit, Unrecovered},
    stable_import,
    store::{
        Store,
        directory::DocumentDirectory,
        drill::testing as hooks,
        fsio,
        kept_notices::{self, KeptCause, KeptOriginal},
        manifest::{self, Manifest, Revision},
        signed,
        testing::scratch,
        witness,
    },
    workspace::{
        checkpoint::Checkpoints,
        recent::{self, ReadingView, Recent},
    },
};
use evb_updater::{ReleaseTag, successor::NextApp};
use futures::{FutureExt, executor::block_on};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const CHILD_ENV: &str = "EVB_TEST_NEXT_ROOT";
const BOARD: &str = "Whiteboard 2026-12-20 10.00.pdf";
const BOARD_2: &str = "Whiteboard 2026-12-20 10.00 (2).pdf";

/// Abundant free space for ordinary fixtures that are not testing disk exhaustion.
fn plenty(_: &Path) -> io::Result<u64> {
    Ok(1 << 40)
}

/// Next's profile and EVB Viewer's, each with its own store.
struct Pair {
    base: PathBuf,
    next: PathBuf,
    profile: PathBuf,
    state: PathBuf,
    root: PathBuf,
}

impl Pair {
    fn at(base: PathBuf) -> Self {
        let profile = base.join("EVB Viewer");
        let state = base.join("evb-viewer-state");
        Self {
            next: base.join(crate::version::NEXT_NAME),
            root: resolve(&profile, &state).unwrap(),
            profile,
            state,
            base,
        }
    }

    fn new() -> Self {
        Self::new_at(scratch("next"))
    }

    fn new_at(base: PathBuf) -> Self {
        let pair = Self::at(base);
        fs::create_dir(&pair.next).unwrap();
        fs::create_dir(&pair.profile).unwrap();
        pair
    }

    /// Unsaved working bytes, drafts on a whiteboard, a protected original, a window with both
    /// documents and choices. EVB Viewer has a document and a window of its own.
    fn filled() -> Self {
        Self::filled_at(scratch("next"))
    }

    fn filled_at(base: PathBuf) -> Self {
        let pair = Self::new_at(base);
        let store = pair.next.join("document-store");
        working_copy(&store, "book", &pair.base.join("book.pdf"));
        let board = pair.next.join("Whiteboards").join(BOARD);
        write(&board, b"%PDF-1.7 drawn by hand");
        draft(&store, "board", &board);
        signed::write(
            &store,
            "book",
            &signed::capture(&pair.base.join("book.pdf")),
        )
        .unwrap();
        window(&store, "w-next", &[("book", "-"), ("board", &text(&board))]);
        write(
            &pair.next.join("settings.json"),
            br#"{"version":2,"theme":"dark","authorName":"Ada"}"#,
        );
        recents(&pair.next, &[&board]);
        let kept = pair.base.join("kept.pdf");
        let notice = KeptOriginal::new(&board, kept, KeptCause::OtherProgram);
        kept_notices::remember(&pair.next, &notice).unwrap();
        working_copy(&pair.root, "own", &pair.base.join("own.pdf"));
        window(&pair.root, "w-own", &[("own", "-")]);
        write(
            &pair.profile.join("settings.json"),
            br#"{"version":2,"authorName":"Grace"}"#,
        );
        pair
    }

    /// A start whose window opens. Whether it said that something moved.
    fn run(&self) -> io::Result<bool> {
        let notice = self.run_with(plenty)?;
        let moved = matches!(notice, Some(Notice::Moved(_)));
        if moved {
            acknowledge(&self.profile, &self.asides());
        }
        Ok(moved)
    }

    fn run_with(&self, free: fn(&Path) -> io::Result<u64>) -> io::Result<Option<Notice>> {
        self.run_exports(free, &mut Recovered::default())
    }

    fn run_exports(
        &self,
        free: fn(&Path) -> io::Result<u64>,
        exports: &mut Recovered,
    ) -> io::Result<Option<Notice>> {
        let mut chosen = Chosen::find_in(&self.profile, None, &self.state)?;
        let mut handover = Exports::default();
        let result = run_in(&self.next, &self.profile, &mut chosen, free, &mut handover);
        *exports = crate::output::recover(handover.roots.iter().map(PathBuf::as_path));
        result.map(|import| import.notice)
    }

    /// The documents that do not simply open: the start leaves them out, or their file is another version.
    fn refused(&self) -> Vec<String> {
        let checked = inspection::inspect(&self.root);
        checked.refused.union(&checked.changed).cloned().collect()
    }

    /// What recovery answers for the draft of the whiteboard.
    fn recover_board(&self) -> Result<(), Unrecovered> {
        let store = Store {
            root: self.root.clone(),
            refused: Default::default(),
            owner: None,
        };
        let page = |index| {
            (index < 3).then_some(crate::layout::PageBox {
                view_box: [0., 0., 600., 800.],
                rotation: 0,
                user_unit: 1.,
            })
        };
        let directory = DocumentDirectory::open(&store, "board").unwrap();
        PilotEdit::recover(self.board(), &store, directory, "tab", page).map(drop)
    }

    fn board(&self) -> PathBuf {
        self.profile.join("Whiteboards").join(BOARD)
    }

    fn manifest(&self, id: &str) -> Manifest {
        let path = self.root.join("documents").join(id).join("manifest.json");
        manifest::decode_bytes(&fs::read(path).unwrap()).unwrap()
    }

    fn records(&self) -> Vec<Value> {
        let dir = self.profile.join("native-migration");
        let mut records: Vec<Value> = fsio::list(&dir)
            .unwrap()
            .iter()
            .filter(|name| name.starts_with("next-") && name.ends_with(".json"))
            .map(|name| json(&dir.join(name)))
            .collect();
        records.sort_by_key(|record| record["id"].to_string());
        records
    }

    fn asides(&self) -> Vec<PathBuf> {
        fsio::list(&self.base)
            .unwrap()
            .into_iter()
            .filter(|name| name.starts_with("EVB Viewer Next moved "))
            .map(|name| self.base.join(name))
            .collect()
    }

    /// Everything of a `filled` pair arrived, once, and Next's profile is complete beside it.
    fn assert_moved(&self, before: &BTreeMap<PathBuf, Vec<u8>>) {
        self.assert_moved_with_left(before, &[]);
    }

    fn assert_moved_with_left(&self, before: &BTreeMap<PathBuf, Vec<u8>>, left: &[&str]) {
        assert!(!self.next.exists());
        let asides = self.asides();
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert_eq!(&files(&asides[0]), before);
        let documents = self.root.join("documents");
        let mut ids = fsio::list(&documents).unwrap();
        ids.sort();
        assert_eq!(ids, ["board", "book", "own"]);
        for id in ["book", "own"] {
            assert_eq!(
                fs::read(documents.join(id).join("r2.pdf")).unwrap(),
                b"first bytes + interrupted append"
            );
        }
        assert!(self.refused().is_empty(), "{:?}", self.refused());
        assert_eq!(
            fsio::list(&self.profile.join("Whiteboards")).unwrap(),
            [BOARD]
        );
        assert_eq!(fs::read(self.board()).unwrap(), b"%PDF-1.7 drawn by hand");
        assert_eq!(
            self.manifest("board").destination.as_deref(),
            Some(text(&self.board()).as_str())
        );
        assert!(signed::read(&self.root, "book").is_some());
        let windows = self.root.join("workspaces");
        let mut names = fsio::list(&windows).unwrap();
        names.sort();
        assert_eq!(names, ["w-next.json", "w-own.json"]);
        let window = json(&windows.join("w-next.json"));
        assert_eq!(window["tabs"]["tab-book"]["directory"], "book");
        assert_eq!(shown(&window, "board"), text(&self.board()));
        let settings = json(&self.profile.join("settings.json"));
        assert_eq!(settings["theme"], "dark");
        assert_eq!(settings["authorName"], "Grace");
        let recent = json(&self.profile.join("recentFiles.json"));
        assert_eq!(recent["files"].as_array().unwrap().len(), 1);
        assert_eq!(recent["files"][0]["originalPath"], text(&self.board()));
        let notices = json(&kept_notices::path(&self.profile));
        assert_eq!(
            notices[kept_notices::normalize_key(&self.board())],
            text(&self.base.join("kept.pdf"))
        );
        let records = self.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["placed"], true);
        assert_eq!(records[0]["left"], json!(left));
        assert!(!self.root.with_file_name("next-import").exists());
        // Nothing more happens on the starts after it.
        assert!(!self.run().unwrap());
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        hooks::clear();
        fsio::NO_CLONE.set(false);
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.base).unwrap();
        }
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// Every file below `dir`, except the two this import itself may add to Next's profile.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(next) = dirs.pop() {
        for name in fsio::list(&next).unwrap() {
            let path = next.join(&name);
            if path.is_dir() {
                dirs.push(path);
            } else if !["native-instance.lock", "moved-to-evb-viewer"].contains(&name.as_str()) {
                let bytes = fs::read(&path).unwrap();
                found.insert(path.strip_prefix(dir).unwrap().to_owned(), bytes);
            }
        }
    }
    found
}

/// The store without the records of the imports, which every move adds to.
fn work_in(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = files(root);
    found.retain(|name, _| !name.starts_with("next-imports"));
    found
}

fn working_copy(store: &Path, id: &str, destination: &Path) {
    let dir = store.join("documents").join(id);
    let revision = dir.join("r2.pdf");
    write(&revision, b"first bytes + interrupted append");
    let mut current = Revision::new(2, "r2.pdf".to_owned(), 11);
    current.witness = Some(witness::content_of_path(&revision, 11).unwrap());
    let mut manifest = Manifest::new("pdf".into(), Some("book.pdf".into()));
    manifest.current = Some(current);
    manifest.next = 3;
    manifest.destination = Some(text(destination));
    fs::write(dir.join("manifest.json"), manifest::encode_bytes(&manifest)).unwrap();
}

/// Unsaved work that only fits `file` as it is now.
fn draft(store: &Path, id: &str, file: &Path) {
    let dir = store.join("documents").join(id);
    let mut manifest = Manifest::new("pdf".into(), Some("draft.pdf".into()));
    manifest.destination = Some(text(file));
    manifest.baseline = witness::file_witness(file, false).unwrap();
    manifest.drafts = Some("drafts-abc.json".into());
    write(
        &dir.join("manifest.json"),
        &manifest::encode_bytes(&manifest),
    );
    let drafts = json!({
        "annotationRecovery": {
            "artifactId": "document-drafts", "documentInstanceId": id, "workingCopyRef": null,
            "workingByteRevision": "1", "annotationMutationGeneration": 1,
            "payload": {"version": 3, "annotationReadRevision": "1",
                "annotationMutationGeneration": 1, "changedFields": {}, "heldFields": {},
                "metadata": {}, "entities": [], "drafts": []}
        },
        "metadata": {"openingPage": {"revision": 1, "dirty": true, "page": 1}}
    });
    fs::write(dir.join("drafts-abc.json"), drafts.to_string()).unwrap();
}

/// A window with one tab for each document and the file it shows.
fn window(store: &Path, name: &str, tabs: &[(&str, &str)]) {
    let views: Vec<_> = tabs
        .iter()
        .map(|(id, source)| json!({"tabId": format!("tab-{id}"), "sourceRef": source}))
        .collect();
    let tabs: serde_json::Map<_, _> = tabs
        .iter()
        .map(|(id, _)| (format!("tab-{id}"), json!({"directory": id, "view": null})))
        .collect();
    let record = json!({"version":1,"tabs":tabs,
        "layout":{"checkpoint":{"version":1,"capturedAt":2,"activePaneId":null,
            "activeTabId":null,"layout":null,"panes":[],"tabs":views}}});
    write(
        &store.join("workspaces").join(format!("{name}.json")),
        record.to_string().as_bytes(),
    );
}

/// The file that a window shows in the tab of this document.
fn shown(window: &Value, id: &str) -> String {
    let tab = window["layout"]["checkpoint"]["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tab| tab["tabId"] == format!("tab-{id}"))
        .unwrap();
    tab["sourceRef"].as_str().unwrap().to_owned()
}

fn recents(profile: &Path, paths: &[&Path]) {
    let files: Vec<_> = paths
        .iter()
        .map(|path| {
            json!({"originalPath": text(path), "backend": "electron", "fileName": "a.pdf",
                "timestamp": 1_700_000_000_000i64, "fileSize": 9})
        })
        .collect();
    let record = json!({"version": 1, "files": files}).to_string();
    write(&profile.join("recentFiles.json"), record.as_bytes());
}

#[test]
fn everything_moves_beside_what_is_there() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

#[test]
fn run_reports_newest_placed_takeover_receipt() {
    let empty = Pair::at(scratch("next-empty"));
    fs::create_dir(&empty.profile).unwrap();
    let mut chosen = Chosen::find_in(&empty.profile, None, &empty.state).unwrap();
    let none = run_in(
        &empty.next,
        &empty.profile,
        &mut chosen,
        plenty,
        &mut Exports::default(),
    )
    .unwrap();
    assert_eq!(none.takeover_receipt, None);

    let pair = Pair::filled();
    let mut chosen = Chosen::find_in(&pair.profile, None, &pair.state).unwrap();
    let first = run_in(
        &pair.next,
        &pair.profile,
        &mut chosen,
        plenty,
        &mut Exports::default(),
    )
    .unwrap();
    let id = pair.records()[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(first.takeover_receipt.as_deref(), Some(id.as_str()));
    drop(chosen);

    let mut chosen = Chosen::find_in(&pair.profile, None, &pair.state).unwrap();
    let later = run_in(
        &pair.next,
        &pair.profile,
        &mut chosen,
        plenty,
        &mut Exports::default(),
    )
    .unwrap();
    assert_eq!(later.takeover_receipt.as_deref(), Some(id.as_str()));
}

#[test]
fn a_failure_at_any_step_leaves_the_work_with_one_owner_and_the_next_start_completes_it() {
    for step in [
        "next-file",
        "next-files",
        "next-document",
        "next-staged",
        "manifest-temp-written",
        "next-merged",
        "next-token",
        "next-receipt",
        "next-rename",
        "next-committed",
        "next-placed",
        "next-finished",
    ] {
        let pair = Pair::filled();
        let before = files(&pair.next);
        hooks::on(step, || Err(io::ErrorKind::StorageFull.into()));
        // By the last one everything is in place, so the reader is not told to wait.
        assert_eq!(pair.run().is_err(), step != "next-finished", "{step}");
        hooks::clear();
        if pair.next.exists() {
            assert_eq!(files(&pair.next), before, "{step}");
            assert!(pair.records().is_empty(), "{step}");
            assert!(!pair.root.with_file_name("next-import").exists(), "{step}");
        }
        pair.run().unwrap();
        pair.assert_moved(&before);
    }
}

/// A child that another thread forks shares the open files until its exec, and with them the lock. The start
/// after a failed one must not take that for a running Next.
#[cfg(target_os = "linux")]
#[test]
fn a_start_after_a_failed_one_is_free_while_a_forked_child_shares_the_lock() {
    use std::{
        cell::RefCell,
        os::fd::{BorrowedFd, OwnedFd},
        rc::Rc,
    };
    let pair = Pair::filled();
    let before = files(&pair.next);
    let shared = Rc::new(RefCell::new(Vec::<OwnedFd>::new()));
    let (lock, child) = (pair.next.join("native-instance.lock"), shared.clone());
    hooks::on("next-staged", move || {
        for entry in fs::read_dir("/proc/self/fd")? {
            let entry = entry?.path();
            if fs::read_link(&entry).is_ok_and(|path| path == lock) {
                let fd = entry.file_name().unwrap().to_str().unwrap();
                // SAFETY: the import that runs this hook keeps the file open.
                let fd = unsafe { BorrowedFd::borrow_raw(fd.parse().unwrap()) };
                child.borrow_mut().push(fd.try_clone_to_owned()?);
            }
        }
        Err(io::ErrorKind::StorageFull.into())
    });
    assert!(pair.run().is_err());
    hooks::clear();
    assert!(!shared.borrow().is_empty());
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

#[test]
fn next_child() {
    if let Some(base) = std::env::var_os(CHILD_ENV) {
        let pair = std::mem::ManuallyDrop::new(Pair::at(base.into()));
        pair.run().unwrap();
    }
}

#[test]
fn a_real_kill_at_any_step_loses_and_doubles_nothing() {
    for stage in [
        "next-file",
        "next-files",
        "next-document",
        "next-document#2",
        "next-staged",
        "next-merged",
        "next-token",
        "next-receipt",
        "next-rename",
        "next-committed",
        "next-placed",
        "next-placed#2",
        "next-placed#4",
        "next-finished",
    ] {
        let pair = Pair::filled();
        let before = files(&pair.next);
        kill_child_at(
            "store::installed::next_tests::next_child",
            CHILD_ENV,
            &pair.base,
            stage,
        );
        eprintln!("next import: killed child at {stage}");
        pair.run().unwrap();
        pair.assert_moved(&before);
    }
}

#[test]
fn a_full_disk_leaves_next_as_it_was() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    fsio::NO_CLONE.set(true);
    let error = pair.run_with(|_| Ok(0)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_eq!(files(&pair.next), before);
    assert!(pair.records().is_empty());
    assert!(!pair.board().exists());
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

/// A second name of the same file would change with it.
#[test]
fn a_program_that_writes_into_a_moved_whiteboard_does_not_reach_the_old_one() {
    for (clones, links) in [(true, true), (false, true), (false, false)] {
        let pair = Pair::filled();
        let from = pair.next.join("Whiteboards");
        let backup = format!("{BOARD}.bak-0123456789abcdef");
        write(&from.join(&backup), b"%PDF-1.7 before");
        let old = fs::OpenOptions::new().write(true).open(from.join(BOARD));
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        old.unwrap().set_modified(then).unwrap();
        // The draft was made for the file with this date.
        draft(
            &pair.next.join("document-store"),
            "board",
            &from.join(BOARD),
        );
        let before = files(&pair.next);
        fsio::NO_CLONE.set(!clones);
        if !links {
            hooks::on("move-hard-link", || Err(io::ErrorKind::Unsupported.into()));
        }
        assert!(pair.run().unwrap());
        hooks::clear();
        assert_eq!(pair.board().metadata().unwrap().modified().unwrap(), then);
        let boards = pair.profile.join("Whiteboards");
        assert_eq!(fsio::list(&boards).unwrap().len(), 2);
        assert!(pair.refused().is_empty());
        let baseline = pair.manifest("board").baseline;
        assert_eq!(
            baseline,
            witness::file_witness(&pair.board(), false).unwrap()
        );
        for name in [BOARD, &backup] {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .open(boards.join(name))
                .unwrap();
            io::Write::write_all(&mut file, b"overwritten").unwrap();
        }
        assert_eq!(files(&pair.asides()[0]), before);
    }
}

/// Some whiteboards fit and the next one does not: none stays, and Next has them all.
#[test]
fn a_disk_that_fills_between_two_whiteboards_keeps_none_of_them() {
    let pair = Pair::filled();
    for name in ["A.pdf", "Work/B.pdf", "Z.pdf"] {
        write(&pair.next.join("Whiteboards").join(name), name.as_bytes());
    }
    let own = pair.profile.join("Whiteboards/A.pdf");
    write(&own, b"A.pdf");
    let (theirs, ours) = (files(&pair.next), files(&pair.profile));
    let mut seen = 0;
    hooks::on("next-file", move || {
        seen += 1;
        if seen == 4 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    });
    let error = pair.run().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    hooks::clear();
    assert_eq!(files(&pair.next), theirs);
    assert_eq!(files(&pair.profile), ours);
    assert!(pair.run().unwrap());
    assert_eq!(files(&pair.asides()[0]), theirs);
    for name in ["A.pdf", "Work/B.pdf", "Z.pdf"] {
        let moved = pair.profile.join("Whiteboards").join(name);
        assert_eq!(fs::read(moved).unwrap(), name.as_bytes());
    }
}

#[test]
fn a_disk_that_fills_after_the_commit_shows_nothing_half_done() {
    for failing in 1..=5 {
        let pair = Pair::filled();
        let before = files(&pair.next);
        let own = files(&pair.root);
        let mut seen = 0;
        hooks::on("next-placed", move || {
            seen += 1;
            if seen == failing {
                return Err(io::ErrorKind::StorageFull.into());
            }
            Ok(())
        });
        let error = pair.run().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull, "{failing}");
        hooks::clear();
        // This start opens EVB Viewer's own work. No window waits for a document that is missing.
        assert!(!pair.next.exists());
        assert_eq!(files(&pair.root), own, "{failing}");
        assert_eq!(files(&pair.asides()[0]), before, "{failing}");
        assert!(pair.run().unwrap(), "{failing}");
        pair.assert_moved(&before);
    }
}

#[test]
fn both_apps_keep_their_different_drafts_of_one_file() {
    let pair = Pair::new();
    let file = pair.base.join("shared.pdf");
    write(&file, b"%PDF-1.7 shared");
    let from = pair.next.join("document-store");
    for (store, id, page) in [(&pair.root, "ours", 1), (&from, "theirs", 2)] {
        draft(store, id, &file);
        let drafts = store.join("documents").join(id).join("drafts-abc.json");
        let mut record = json(&drafts);
        record["metadata"]["openingPage"]["page"] = page.into();
        fs::write(&drafts, record.to_string()).unwrap();
        window(store, &format!("w-{id}"), &[(id, &text(&file))]);
    }
    let ours = files(&pair.root);
    let theirs = files(&from.join("documents/theirs"));
    assert!(pair.run().unwrap());
    let after = files(&pair.root);
    assert!(ours.iter().all(|(path, bytes)| after[path] == *bytes));
    assert_eq!(files(&pair.root.join("documents/theirs")), theirs);
    assert!(pair.refused().is_empty());
    assert_eq!(fs::read(&file).unwrap(), b"%PDF-1.7 shared");
    // Each window still shows the file with its own unsaved work.
    let store = Store::open(&pair.root).unwrap();
    for (id, page) in [("ours", 1), ("theirs", 2)] {
        let record = json(&pair.root.join("workspaces").join(format!("w-{id}.json")));
        let tab = &record["tabs"][format!("tab-{id}")];
        assert_eq!(tab["directory"], id);
        assert_eq!(shown(&record, id), text(&file));
        let document = DocumentDirectory::open(&store, id).unwrap();
        assert!(document.state().dirty && !document.state().damaged);
        let drafts = document.drafts().unwrap().unwrap();
        assert_eq!(drafts["metadata"]["openingPage"]["page"], page);
    }
}

/// The import copies such a document like every other one, and only this start leaves it out.
#[test]
fn work_on_a_silent_drive_moves_and_opens_at_a_later_start() {
    use crate::store::reach::drills::{Dead, next_start};
    let pair = Pair::new();
    let from = pair.next.join("document-store");
    for id in ["far", "near"] {
        let file = pair.base.join(format!("{id}.pdf"));
        write(&file, b"%PDF-1.7 a file");
        draft(&from, id, &file);
    }
    let theirs = files(&from.join("documents"));
    let far = pair.base.join("far.pdf");
    let drive = Dead::new(&far);
    assert_eq!(pair.run_with(plenty).unwrap(), Some(Notice::Moved(vec![])));
    assert_eq!(files(&pair.root.join("documents")), theirs);
    let waits = |id: &str| inspection::waits_for_drive(&pair.root.join("documents").join(id));
    assert!(pair.refused().is_empty() && waits("far") && !waits("near"));
    // A later start does not take it for lost either, and brings nothing a second time.
    assert_eq!(pair.asides().len(), 1);
    pair.run().unwrap();
    assert_eq!(files(&pair.root.join("documents")), theirs);
    drive.answer();
    next_start(&far);
    assert!(pair.refused().is_empty() && !waits("far"));
}

#[test]
fn whiteboards_in_folders_move_with_their_tabs_drafts_and_recents() {
    let pair = Pair::new();
    let store = pair.next.join("document-store");
    let from = pair.next.join("Whiteboards");
    let to = pair.profile.join("Whiteboards");
    let deep = Path::new("Work").join("2026").join(BOARD);
    let taken = Path::new("Work").join("plan.pdf");
    let blocked = Path::new("Home").join("list.pdf");
    for (id, file) in [("deep", &deep), ("taken", &taken), ("blocked", &blocked)] {
        write(&from.join(file), format!("%PDF-1.7 {id}").as_bytes());
        draft(&store, id, &from.join(file));
    }
    // EVB Viewer has a folder of one name with another file in it, and a file of the other name.
    write(&to.join(&taken), b"%PDF-1.7 another plan");
    write(&to.join("Home"), b"a file");
    window(&store, "w-next", &[("deep", &text(&from.join(&deep)))]);
    recents(&pair.next, &[&from.join(&deep)]);
    let before = files(&pair.next);
    assert_eq!(pair.run_with(plenty).unwrap(), Some(Notice::Moved(vec![])));
    for (id, file) in [
        ("deep", to.join(&deep)),
        ("taken", to.join("Work").join("plan (2).pdf")),
        ("blocked", to.join("Home (2)").join("list.pdf")),
    ] {
        assert_eq!(
            fs::read(&file).unwrap(),
            format!("%PDF-1.7 {id}").as_bytes()
        );
        assert_eq!(
            pair.manifest(id).destination.as_deref(),
            Some(text(&file).as_str())
        );
    }
    assert!(pair.refused().is_empty(), "{:?}", pair.refused());
    assert_eq!(fs::read(to.join(&taken)).unwrap(), b"%PDF-1.7 another plan");
    assert_eq!(fs::read(to.join("Home")).unwrap(), b"a file");
    let window = json(&pair.root.join("workspaces/w-next.json"));
    assert_eq!(shown(&window, "deep"), text(&to.join(&deep)));
    let recent = json(&pair.profile.join(recent::FILE));
    assert_eq!(recent["files"][0]["originalPath"], text(&to.join(&deep)));
    assert_eq!(files(&pair.asides()[0]), before);
    assert_eq!(pair.records()[0]["left"], json!([]));
}

#[test]
fn every_recent_file_moves_with_the_place_it_was_left_at() {
    let pair = Pair::new();
    let own = pair.base.join("own.pdf");
    write(&own, b"%PDF-1.7 own");
    let place = |page| ReadingView {
        current_page: page,
        page_count: 80,
        zoom: 1.5,
        zoom_mode: "custom".into(),
        view_mode: "single".into(),
        continuous_scroll: true,
        view_rotation: 0,
        anchor: None,
    };
    let mut there = Recent::load(Some(&pair.next), false).unwrap();
    let mut expected = BTreeSet::from([text(&own)]);
    for page in 1..=12 {
        let file = pair.next.join("Whiteboards").join(format!("{page}.pdf"));
        write(&file, format!("%PDF-1.7 {page}").as_bytes());
        there.opened(&file).unwrap();
        there
            .remember(
                &file,
                &witness::path_fact(&file).unwrap().unwrap(),
                place(page),
            )
            .unwrap();
        let file = pair.profile.join("Whiteboards").join(format!("{page}.pdf"));
        expected.insert(text(&file));
    }
    assert!(pair.next.join(recent::OLDER_FILE).exists());
    let mut here = Recent::load(Some(&pair.profile), false).unwrap();
    here.opened(&own).unwrap();
    assert!(pair.run().unwrap());
    let here = Recent::load(Some(&pair.profile), false).unwrap();
    let found = here.entries();
    assert_eq!(found.len(), 13);
    assert_eq!(
        found
            .iter()
            .map(|entry| entry.original_path.clone())
            .collect::<BTreeSet<_>>(),
        expected
    );
    assert!(found.is_sorted_by_key(|entry| std::cmp::Reverse(entry.timestamp())));
    for page in [1, 12] {
        let file = pair.profile.join("Whiteboards").join(format!("{page}.pdf"));
        assert_eq!(Recent::view(found, &file), Some(place(page)));
    }
}

/// Next saved the switch when its question opened, so there it is no yes. An older Next also leaves
/// the yes of a newer one in the file when it changes the switch.
#[test]
fn external_mcp_of_next_is_taken_over_only_with_its_yes() {
    crate::assistant::consent::IS_NEXT.set(true);
    for (settings, taken) in [
        (json!({"version": 2, "agentMcpEnabled": true}), false),
        (json!({"version": 2, "agentMcpAllowed": true}), true),
        (
            json!({"version": 2, "agentMcpEnabled": true, "agentMcpAllowed": true}),
            false,
        ),
        (
            json!({"version": 2, "agentMcpEnabled": false, "agentMcpAllowed": true}),
            false,
        ),
    ] {
        let pair = Pair::new();
        write(
            &pair.next.join("settings.json"),
            settings.to_string().as_bytes(),
        );
        // An update of Next itself takes it the same way.
        let started = crate::shell::settings::Settings::load(Some(&pair.next));
        assert_eq!(started.active.agent_mcp, taken, "{settings}");
        pair.run().unwrap();
        // Without a choice to take over there is no file.
        let merged = fs::read_to_string(pair.profile.join("settings.json")).unwrap_or_default();
        let merged: Value = serde_json::from_str(&merged).unwrap_or_default();
        assert_eq!(merged["agentMcpEnabled"] == true, taken, "{settings}");
    }
    crate::assistant::consent::IS_NEXT.set(false);
}

#[test]
fn choices_of_next_fill_what_evb_viewer_has_not_decided() {
    let pair = Pair::new();
    let settings = |profile: &Path, value: Value| {
        write(&profile.join("settings.json"), value.to_string().as_bytes());
    };
    let models = |profile: &Path, value: Value| {
        write(
            &profile.join("assistant/preferences.json"),
            value.to_string().as_bytes(),
        );
    };
    settings(
        &pair.next,
        json!({"version": 2, "usageCountEnabled": false, "agentMcpEnabled": true,
            "reopenWhereLeft": false}),
    );
    settings(
        &pair.profile,
        json!({"version": 2, "agentMcpEnabled": false}),
    );
    models(
        &pair.next,
        json!({"version": 1,
            "choices": {"one": {"model": "theirs", "effort": null, "fast": false},
                "two": {"model": "theirs", "effort": null, "fast": true}},
            "favorites": {"one": ["a", "b"]}}),
    );
    models(
        &pair.profile,
        json!({"version": 1,
            "choices": {"one": {"model": "ours", "effort": null, "fast": false}},
            "favorites": {"one": ["b", "c"]}}),
    );
    assert!(pair.run().unwrap());
    let settings = json(&pair.profile.join("settings.json"));
    assert_eq!(settings["usageCountEnabled"], false);
    assert_eq!(settings["agentMcpEnabled"], false);
    assert_eq!(settings["reopenWhereLeft"], false);
    let models = json(&pair.profile.join("assistant/preferences.json"));
    assert_eq!(models["choices"]["one"]["model"], "ours");
    assert_eq!(models["choices"]["two"]["model"], "theirs");
    assert_eq!(models["favorites"]["one"], json!(["b", "c", "a"]));
}

#[test]
fn import_and_takeover_carry_scan_order_without_displacing_target_choices() {
    use crate::scan::{
        preferences::{choose_order, load},
        settings::ReadingOrder::{Auto, Ltr, Rtl},
    };
    for (source, target) in [
        (Ltr, None),
        (Rtl, Some(Auto)),
        (Auto, Some(Rtl)),
        (Rtl, Some(Ltr)),
    ] {
        for takeover in [false, true] {
            let pair = Pair::new();
            choose_order(&pair.next, source);
            if let Some(order) = target {
                choose_order(&pair.profile, order);
            }
            if takeover {
                pair.run().unwrap();
                assert_eq!(pair.records()[0]["left"], json!([]));
            } else {
                let _ = crate::stable_import::run_sync(&pair.next, &pair.profile);
            }
            let got = load(&pair.profile, 2.).unwrap().preferences.reading_order;
            assert_eq!(got, target.unwrap_or(source));
        }
    }
}

/// The general choices of Next are the usual ones here, so only the documents have something.
#[test]
fn scan_choices_of_single_documents_move_with_the_newest_first() {
    let hash = |number: u32| format!("{number:064x}");
    let entry = |used: u32, mode: &str| json!({"layoutMode": mode, "lastUsedAtMs": used});
    let save = |profile: &Path, entries: serde_json::Map<String, Value>| {
        let record = json!({"schemaVersion": 2, "settings": {}, "documentOverrides": entries});
        write(
            &crate::scan::preferences::path(profile),
            record.to_string().as_bytes(),
        );
    };
    let pair = Pair::new();
    save(
        &pair.next,
        (1..=60).map(|n| (hash(n), entry(n, "theirs"))).collect(),
    );
    save(
        &pair.profile,
        [(hash(60), entry(1, "ours"))].into_iter().collect(),
    );
    assert!(pair.run().unwrap());
    assert_eq!(pair.records()[0]["left"], json!([]));
    let moved = json(&crate::scan::preferences::path(&pair.profile));
    let entries = moved["documentOverrides"].as_object().unwrap();
    assert_eq!(entries.len(), 50);
    assert_eq!(entries[&hash(60)], entry(1, "ours"));
    assert_eq!(entries[&hash(59)], entry(59, "theirs"));
    assert!(entries.contains_key(&hash(11)) && !entries.contains_key(&hash(10)));
}

/// The rule behind the import: what is not carried is named and stays, or is worth nothing.
#[test]
fn every_file_of_next_is_carried_or_named_or_only_its_own() {
    let pair = Pair::filled();
    let next = |name: &str| pair.next.join(name);
    for name in OWN {
        let file = if name == "preview-cache" {
            "preview-cache/ab.png"
        } else {
            name
        };
        write(&next(file), b"x");
    }
    for name in stable_import::PROFILE_FILES {
        if !next(name).exists() {
            write(&next(name), b"{ torn");
        }
    }
    write(
        &next("assistant/native-secrets.json"),
        br#"{"version":1,"profile":"p","entries":[
            {"instance":"one","field":"apiKey","generation":1,"state":"active"}]}"#,
    );
    let mut named = vec![
        recent::OLDER_FILE,
        crate::scan::preferences::FILE_NAME,
        "assistant/providers.json",
        "assistant/preferences.json",
        "assistant/native-secrets.json",
    ];
    for name in [
        "settings.json.corrupt-1",
        "assistant/cwd/plan.md",
        "assistant/later.json",
        "assistant/pi/notes.txt",
        "agent-mcp/later",
        "tessdata/my-own.traineddata",
        "document-store/later",
        "later-folder/note.txt",
    ] {
        write(&next(name), b"mine");
        named.push(name.strip_suffix("/note.txt").unwrap_or(name));
    }
    // A download that was cut, a write that was cut.
    write(&next("tessdata/eng.traineddata.part"), b"x");
    write(&next(".settings.json.tmp"), b"x");
    let before = files(&pair.next);
    let notice = pair.run_with(plenty).unwrap();
    let aside = pair.asides()[0].clone();
    assert_eq!(notice, Some(Notice::Moved(vec![aside.clone()])));
    let records = pair.records();
    let left: BTreeSet<_> = records[0]["left"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert_eq!(left, named.into_iter().collect());
    take_models_from(&pair.next, &pair.profile).unwrap();
    assert_eq!(files(&aside), before);
}

/// Older versions of Next stored previews of protected PDFs too, and no name tells which.
#[test]
fn only_the_previews_leave_the_profile_that_was_set_aside() {
    let pair = Pair::filled();
    let cache = |name: &str| pair.next.join("preview-cache").join(name);
    // The user's own files among the previews, and beside them.
    write(&cache("notes.txt"), b"mine");
    write(&cache("my folder/page.jpg"), b"mine");
    write(&pair.next.join("later-folder/note.txt"), b"mine");
    let (book, visited) = ("ab".repeat(32), "cd".repeat(32));
    for name in [
        "invoice.pdf",
        "p000001 copy.jpg",
        "p1.jpg",
        "p000001.jpg.tmp",
        "meta.json.bak",
        "notes/p000001.jpg",
    ] {
        write(&cache(&format!("{visited}/{name}")), b"mine");
    }
    let kept = files(&pair.next);
    let id = "0b9f6c1e-52a4-4d1f-9a57-3f0c2e8d7a61";
    for name in ["meta.json", "p000001.jpg", "p1234567.jpg"] {
        for folder in [&book, &visited] {
            write(&cache(&format!("{folder}/{name}")), b"a protected page");
            write(&cache(&format!("{folder}/{name}.{id}.tmp")), b"a part");
        }
    }
    pair.run_with(plenty).unwrap();
    let aside = pair.asides()[0].clone();
    // A later start, which moves nothing.
    remove_previews_beside(&pair.next, &pair.profile).unwrap();
    assert_eq!(files(&aside), kept);
    assert!(!aside.join("preview-cache").join(&book).exists(), "empty");
}

/// The folder of the previews can be a link to another drive with files of the user.
#[cfg(unix)]
#[test]
fn a_link_among_the_set_aside_files_is_not_followed() {
    let pair = Pair::filled();
    let elsewhere = pair.base.join("elsewhere");
    let page = elsewhere.join("ab".repeat(32)).join("p000001.jpg");
    write(&page, b"not ours");
    std::os::unix::fs::symlink(&elsewhere, pair.next.join("preview-cache")).unwrap();
    pair.run_with(plenty).unwrap();
    remove_previews_beside(&pair.next, &pair.profile).unwrap();
    assert!(page.is_file());
}

#[test]
fn a_key_reference_that_was_deleted_holds_nothing_back() {
    let pair = Pair::filled();
    write(
        &pair.next.join("assistant/native-secrets.json"),
        br#"{"version":1,"profile":"p","entries":[
            {"instance":"one","field":"apiKey","generation":2,"state":"revoked"}]}"#,
    );
    assert!(pair.run().unwrap());
    assert_eq!(pair.records()[0]["left"], json!([]));
}

#[test]
fn a_whiteboard_whose_name_is_taken_gets_a_new_one_everywhere() {
    let pair = Pair::filled();
    write(&pair.board(), b"%PDF-1.7 another drawing");
    let same = "Whiteboard 2026-12-21 09.00.pdf";
    for profile in [&pair.next, &pair.profile] {
        write(&profile.join("Whiteboards").join(same), b"%PDF-1.7 same");
    }
    assert!(pair.run().unwrap());
    let boards = pair.profile.join("Whiteboards");
    let mut names = fsio::list(&boards).unwrap();
    names.sort();
    assert_eq!(names, [BOARD_2, BOARD, same]);
    assert_eq!(fs::read(pair.board()).unwrap(), b"%PDF-1.7 another drawing");
    let moved = boards.join(BOARD_2);
    assert_eq!(fs::read(&moved).unwrap(), b"%PDF-1.7 drawn by hand");
    assert!(crate::whiteboard::is_whiteboard_path(&moved));
    assert_eq!(
        pair.manifest("board").destination.as_deref(),
        Some(text(&moved).as_str())
    );
    assert!(pair.refused().is_empty());
    let recent = json(&pair.profile.join("recentFiles.json"));
    assert_eq!(recent["files"][0]["originalPath"], text(&moved));
}

#[test]
fn every_kept_copy_is_known_under_its_new_name() {
    let pair = Pair::new();
    let boards = |profile: &Path| profile.join("Whiteboards");
    let copies = [
        ("one.pdf", KeptCause::FailedSave),
        ("two.pdf", KeptCause::OtherProgram),
        ("three.pdf", KeptCause::OtherProgram),
    ];
    let notice =
        |dir: &Path, copy: &str, cause| KeptOriginal::new(&dir.join(BOARD), dir.join(copy), cause);
    let theirs = boards(&pair.next);
    write(&theirs.join(BOARD), b"%PDF-1.7 drawn by hand");
    for (copy, cause) in copies {
        write(&theirs.join(copy), copy.as_bytes());
        let notice = notice(&theirs, copy, cause);
        // The first as a Save leaves it that was cut right after.
        match cause {
            KeptCause::FailedSave => drop(kept_notices::note(&pair.next, &notice).unwrap()),
            _ => kept_notices::remember(&pair.next, &notice).unwrap(),
        }
    }
    let ours = boards(&pair.profile);
    write(&ours.join(BOARD), b"%PDF-1.7 drawn by hand");
    write(&ours.join("ours.pdf"), b"ours");
    let own = notice(&ours, "ours.pdf", KeptCause::OtherProgram);
    kept_notices::remember(&pair.profile, &own).unwrap();
    assert!(pair.run().unwrap());
    let found = kept_notices::find(&pair.profile, &ours.join(BOARD));
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found.contains(&own));
    for (copy, cause) in copies {
        // `one.pdf` was written by `note` alone without a version fact, so it reports as unverified.
        let expected = if cause == KeptCause::FailedSave {
            KeptCause::Unverified
        } else {
            cause
        };
        assert!(found.contains(&notice(&ours, copy, expected)), "{found:?}");
    }
}

/// The takeover is cut after the list was written, and the next one reads the same list again. Its entries can be
/// of a build that wrote no receipts, and the list here can have the same copy without one.
#[test]
fn a_notice_dismissed_after_a_cut_import_does_not_come_back() {
    for has_receipt in [false, true] {
        for is_here_already in [false, true] {
            for is_dismissed_between in [false, true] {
                let pair = Pair::filled();
                let (book, kept) = (
                    pair.base.join("Told.pdf"),
                    pair.base.join("Told (original).pdf"),
                );
                write(&book, b"%PDF-1.7 told");
                write(&kept, b"%PDF-1.7 before");
                let entry = json!({ kept_notices::normalize_key(&book): text(&kept) }).to_string();
                let list = kept_notices::path(&pair.next);
                if has_receipt {
                    fs::remove_file(&list).unwrap();
                    let notice = KeptOriginal::new(&book, kept.clone(), KeptCause::OtherProgram);
                    kept_notices::remember(&pair.next, &notice).unwrap();
                } else {
                    write(&list, entry.as_bytes());
                }
                if is_here_already {
                    write(&kept_notices::path(&pair.profile), entry.as_bytes());
                }
                let find = || kept_notices::find(&pair.profile, &book);
                let dismiss = || kept_notices::forget(&pair.profile, &find()[0]).unwrap();

                hooks::on("next-merged", || Err(io::ErrorKind::Interrupted.into()));
                assert!(pair.run().is_err());
                hooks::clear();
                assert_eq!(find().len(), 1);
                if is_dismissed_between {
                    dismiss();
                }
                assert!(pair.run().unwrap());
                assert_eq!(find().len(), usize::from(!is_dismissed_between));
                if !is_dismissed_between {
                    dismiss();
                }
                let case = (has_receipt, is_here_already, is_dismissed_between);
                assert_eq!(find(), [], "{case:?}");
            }
        }
    }
}

/// Dismissing a legacy imported notice suppresses only that verified version: a newer version under the same
/// name, or an unreadable/missing file whose version cannot be established during the retry, is shown.
#[test]
fn a_dismissed_legacy_notice_does_not_hide_a_new_or_unverified_version() {
    for is_unverified in [false, true] {
        let pair = Pair::filled();
        let (book, kept) = (
            pair.base.join("Told.pdf"),
            pair.base.join("Told (original).pdf"),
        );
        write(&book, b"%PDF-1.7 told");
        write(&kept, b"%PDF-1.7 before");
        let entry = json!({ kept_notices::normalize_key(&book): text(&kept) }).to_string();
        write(&kept_notices::path(&pair.next), entry.as_bytes());
        let find = || kept_notices::find(&pair.profile, &book);
        let dismiss = || kept_notices::forget(&pair.profile, &find()[0]).unwrap();

        hooks::on("next-merged", || Err(io::ErrorKind::Interrupted.into()));
        assert!(pair.run().is_err());
        hooks::clear();
        assert_eq!(find().len(), 1);
        dismiss();
        assert_eq!(find(), []);

        let away = pair.base.join("away.pdf");
        if is_unverified {
            fs::rename(&kept, &away).unwrap();
        } else {
            write(&kept, b"%PDF-1.7 newer");
        }
        assert!(pair.run().unwrap());
        if is_unverified {
            fs::rename(&away, &kept).unwrap();
        }
        assert_eq!(
            find().len(),
            1,
            "is_unverified={is_unverified}: dismissed legacy notice must not suppress a new or unverified copy"
        );
    }
}

#[test]
fn an_interrupted_save_of_a_whiteboard_moves_with_it() {
    let pair = Pair::new();
    let from = pair.next.join("Whiteboards");
    let backup = format!("{BOARD}.bak-0123456789abcdef");
    write(&from.join(&backup), b"%PDF-1.7 before");
    write(&from.join(BOARD), b"%PDF-1.7 after");
    let journal = json!({"destinationPath": text(&from.join(BOARD)),
        "backupPath": text(&from.join(&backup))});
    write(
        &from.join(format!("{BOARD}.evb-atomic-replace.json")),
        journal.to_string().as_bytes(),
    );
    write(&pair.board(), b"%PDF-1.7 another drawing");
    // The second run finds what a cut first one already put there.
    hooks::on("next-merged", || Err(io::ErrorKind::Interrupted.into()));
    assert!(pair.run().is_err());
    hooks::clear();
    assert!(pair.run().unwrap());
    let to = pair.profile.join("Whiteboards");
    assert_eq!(fsio::list(&to).unwrap().len(), 4);
    let backup = to.join(format!("{BOARD_2}.bak-0123456789abcdef"));
    assert_eq!(fs::read(&backup).unwrap(), b"%PDF-1.7 before");
    let journal = json(&to.join(format!("{BOARD_2}.evb-atomic-replace.json")));
    assert_eq!(journal["destinationPath"], text(&to.join(BOARD_2)));
    assert_eq!(journal["backupPath"], text(&backup));
}

#[test]
fn an_id_both_stores_use_is_renamed_in_every_record() {
    let pair = Pair::new();
    let store = pair.next.join("document-store");
    let file = pair.base.join("book.pdf");
    write(&file, b"%PDF-1.7 book");
    for root in [&pair.root, &store] {
        draft(root, "book", &file);
        window(root, "w-1", &[("book", "-")]);
    }
    signed::write(&store, "book", &signed::capture(&file)).unwrap();
    let own = files(&pair.root);
    assert!(pair.run().unwrap());
    let after = files(&pair.root);
    assert!(own.iter().all(|(path, bytes)| after[path] == *bytes));
    let ids = fsio::list(&pair.root.join("documents")).unwrap();
    let id = ids.iter().find(|id| *id != "book").unwrap();
    assert_eq!(ids.len(), 2);
    assert!(pair.refused().is_empty());
    assert!(signed::read(&pair.root, id).is_some());
    let windows = pair.root.join("workspaces");
    let moved = fsio::list(&windows)
        .unwrap()
        .into_iter()
        .find(|name| name != "w-1.json")
        .unwrap();
    assert_eq!(
        json(&windows.join(moved))["tabs"]["tab-book"]["directory"],
        *id
    );
}

#[test]
fn a_running_next_is_left_alone() {
    let pair = Pair::filled();
    let lock = File::create(pair.next.join("native-instance.lock")).unwrap();
    lock.try_lock().unwrap();
    let before = files(&pair.next);
    assert_eq!(pair.run_with(plenty).unwrap(), Some(Notice::Later));
    assert_eq!(files(&pair.next), before);
    assert!(pair.records().is_empty());
    // A child that another test starts just now shares the file until its exec.
    lock.unlock().unwrap();
    drop(lock);
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

/// The two places where Next records an export: its store, and its profile for the log.
const RECORDS: [&str; 2] = ["document-store", ""];

#[test]
fn an_export_that_was_cut_in_next_is_settled_when_its_work_moves() {
    for at in Cut::POINTS {
        for place in RECORDS {
            let pair = Pair::filled();
            let before = files(&pair.next);
            let cut = Cut::new(pair.base.join("out"), &pair.next.join(place), at);
            let mut exports = Recovered::default();
            let notice = pair.run_exports(plenty, &mut exports).unwrap();
            assert!(matches!(notice, Some(Notice::Moved(_))));
            assert_eq!(cut.files(), cut.settled(), "{at} in {place:?}");
            acknowledge(&pair.profile, &pair.asides());
            exports.told();
            let left = if place.is_empty() {
                "export-recovery"
            } else {
                "document-store/export-recovery"
            };
            pair.assert_moved_with_left(&before, &[left]);
            assert_eq!(cut.files(), cut.settled(), "{at} in {place:?}");
        }
    }
}

#[test]
fn a_failed_next_move_hands_the_actual_locked_folder_to_export_recovery() {
    for moved in [false, true] {
        let pair = Pair::filled();
        let out = pair.base.join("out");
        Cut::new(
            out.clone(),
            &pair.next.join("document-store"),
            "export-installed",
        );
        let next = pair.next.clone();
        hooks::on("next-rename", move || {
            if moved {
                let id = fs::read_to_string(next.join("moved-to-evb-viewer"))?;
                fs::rename(
                    &next,
                    next.with_file_name(format!("EVB Viewer Next moved {id}")),
                )?;
            }
            Err(io::ErrorKind::Interrupted.into())
        });
        let mut exports = Exports::default();
        let mut chosen = Chosen::find_in(&pair.profile, None, &pair.state).unwrap();
        assert!(run_in(&pair.next, &pair.profile, &mut chosen, plenty, &mut exports).is_err());
        hooks::clear();
        let folder = if moved {
            pair.asides().remove(0)
        } else {
            pair.next.clone()
        };
        let lock = File::open(folder.join("native-instance.lock")).unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        let recovered = crate::output::recover(exports.roots.iter().map(PathBuf::as_path));
        assert_eq!(fs::read(&recovered.kept[0].copy).unwrap(), b"old");
        assert_eq!(fs::read(out.join("old.tif")).unwrap(), b"first");
        // The start that failed also holds the store it had chosen.
        drop((exports, chosen));
        lock.try_lock().unwrap();
        lock.unlock().unwrap();
        drop(lock);
        pair.run().unwrap();
        assert_eq!(pair.asides().len(), 1);
    }
}

#[test]
fn importing_next_does_not_wait_out_a_silent_export_drive() {
    use crate::store::reach::drills;
    let pair = Pair::filled();
    let out = pair.base.join("out");
    Cut::new(
        out.clone(),
        &pair.next.join("document-store"),
        "export-installed",
    );
    let target = out.canonicalize().unwrap().join("old.tif");
    let drive = drills::Dead::in_reads(&target);
    let mut exports = Exports::default();
    let mut chosen = Chosen::find_in(&pair.profile, None, &pair.state).unwrap();
    let import = run_in(&pair.next, &pair.profile, &mut chosen, plenty, &mut exports).unwrap();
    drive.answer();
    drills::next_start(&target);
    assert!(matches!(import.notice, Some(Notice::Moved(_))));
    let recovered = crate::output::recover(exports.roots.iter().map(PathBuf::as_path));
    assert!(recovered.problems.is_empty(), "{:?}", recovered.problems);
    assert_eq!(fs::read(&recovered.kept[0].copy).unwrap(), b"old");
    assert_eq!(fs::read(target).unwrap(), b"first");
}

/// The last versions of Next write records without the contents of the files.
#[test]
fn a_cut_export_of_an_older_next_is_settled_too() {
    for at in Cut::POINTS {
        for place in RECORDS {
            let pair = Pair::filled();
            let before = files(&pair.next);
            let store = pair.next.join(place);
            let cut = Cut::new(pair.base.join("out"), &store, at);
            cut.forget_contents(&store);
            let plan = Cut::record(&store).unwrap();
            let journal = plan.parent().unwrap().strip_prefix(&pair.next).unwrap();
            let mut exports = Recovered::default();
            let notice = pair.run_exports(plenty, &mut exports).unwrap();
            let aside = pair.asides()[0].clone();
            assert!(exports.problems.is_empty(), "{at} in {place:?}");
            assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
            let left = [if place.is_empty() {
                "export-recovery"
            } else {
                "document-store/export-recovery"
            }];
            assert_eq!(notice, Some(Notice::Moved(vec![aside.clone()])));
            if at == "s4-displaced" {
                assert!(exports.kept.is_empty());
            } else {
                let mut pending = files(&aside);
                assert_eq!(
                    pending.remove(&journal.join(crate::jobs::scratch::OWNER_FILE)),
                    Some(vec![])
                );
                assert!(pending.remove(&kept_notices::path(journal)).is_some());
                assert_eq!(pending, before);
                assert_eq!(exports.kept.len(), 1);
                let kept = kept_notices::find(&aside.join(journal), &exports.kept[0].target);
                assert_eq!(kept.len(), 1);
                assert_eq!(kept[0].kept, exports.kept[0].copy);
                assert_eq!(fs::read(&kept[0].kept).unwrap(), b"old");
                let strings = crate::shell::catalog::Strings::default();
                assert!(exports.notices(&strings)[0].contains("old (original).tif"));
            }
            acknowledge(&pair.profile, &pair.asides());
            exports.told();
            pair.assert_moved_with_left(&before, &left);
            assert_eq!(cut.files(), cut.settled_without_contents(), "{at}");
        }
    }
}

/// The record goes with the folder that is set aside. The user is told where that is, and every
/// start tries again.
#[test]
fn a_cut_export_of_next_waits_for_its_drive_in_the_folder_that_is_set_aside() {
    for at in Cut::POINTS {
        for place in RECORDS {
            let pair = Pair::filled();
            let store = pair.next.join(place);
            let cut = Cut::new(pair.base.join("out"), &store, at);
            cut.unplug();
            let mut exports = Recovered::default();
            let notice = pair.run_exports(plenty, &mut exports).unwrap();
            let aside = pair.asides()[0].clone();
            assert_eq!(notice, Some(Notice::Moved(vec![aside.clone()])), "{at}");
            acknowledge(&pair.profile, &pair.asides());
            assert_eq!(exports.problems.len(), 1, "{at}");
            let strings = crate::shell::catalog::Strings::default();
            assert_eq!(exports.notices(&strings).len(), 1);
            exports.told();
            assert!(!pair.next.exists());
            let left = match place {
                "" => "export-recovery",
                _ => "document-store/export-recovery",
            };
            assert_eq!(pair.records()[0]["left"], json!([left]));
            let store = aside.join(place);
            for _ in 0..2 {
                let mut exports = Recovered::default();
                let notice = pair.run_exports(plenty, &mut exports).unwrap();
                assert_eq!(notice, None);
                assert_eq!(exports.problems.len(), 1, "{at}");
                // Told already, although the record has another place now.
                assert!(exports.notices(&strings).is_empty());
                assert!(Cut::record(&store).unwrap().is_file());
            }
            cut.plug();
            for told in [1, 0] {
                let mut exports = Recovered::default();
                pair.run_exports(plenty, &mut exports).unwrap();
                assert_eq!(exports.notices(&strings).len(), told, "{at}");
                exports.told();
                assert!(exports.problems.is_empty(), "{:?}", exports.problems);
                assert_eq!(cut.files(), cut.settled(), "{at} in {place:?}");
                assert_eq!(Cut::record(&store), None);
            }
        }
    }
}

/// Next has ended for its user, and a Save of it still waits in its drive.
#[cfg(unix)]
#[test]
fn a_file_that_next_can_still_change_stays_locked_after_its_work_moved() {
    use crate::store::{lease, name_locks};
    let pair = Pair::filled();
    let file = pair.base.join("own.pdf");
    let left = name_locks::testing::left(&pair.state, &file);
    for _ in 0..2 {
        // Each time as another start.
        name_locks::begin(&pair.state);
        let _ = pair.run().unwrap();
        assert!(!pair.next.exists());
        assert!(lease::is_left_locked(&file));
        assert!(lease::lock_destination(&file).is_err());
        lease::lock_destination(&pair.base.join("else.pdf")).unwrap();
    }
    drop(left);
    lease::lock_destination(&file).unwrap();
}

/// As a file that another program holds open does.
#[test]
fn an_export_that_fails_to_settle_does_not_hold_the_work_back() {
    let pair = Pair::filled();
    let store = pair.next.join("document-store");
    let cut = Cut::new(pair.base.join("out"), &store, "export-installed");
    hooks::on("export-restore", || {
        Err(io::ErrorKind::PermissionDenied.into())
    });
    let mut exports = Recovered::default();
    let notice = pair.run_exports(plenty, &mut exports).unwrap();
    hooks::clear();
    assert!(matches!(notice, Some(Notice::Moved(_))), "{notice:?}");
    assert_eq!(exports.problems.len(), 1);
    assert_ne!(cut.files(), cut.settled());
    pair.run().unwrap();
    assert_eq!(cut.files(), cut.settled());
}

/// A failed import still presents and acknowledges its kept-original notice.
#[test]
fn a_kept_original_of_next_is_told_also_when_the_import_fails() {
    let pair = Pair::filled();
    let store = pair.next.join("document-store");
    let out = pair.base.join("out");
    Cut::new(out.clone(), &store, "export-installed");
    fs::write(out.join("other"), b"third party").unwrap();
    fs::rename(out.join("other"), out.join("old.tif")).unwrap();
    hooks::on("next-files", || Err(io::ErrorKind::StorageFull.into()));
    let mut exports = Recovered::default();
    pair.run_exports(plenty, &mut exports).unwrap_err();
    hooks::clear();
    assert_eq!(exports.kept.len(), 1);
    assert_eq!(fs::read(&exports.kept[0].copy).unwrap(), b"old");
    assert_eq!(fs::read(out.join("old.tif")).unwrap(), b"third party");
    exports.told();
    let mut exports = Recovered::default();
    pair.run_exports(plenty, &mut exports).unwrap();
    assert!(exports.kept.is_empty() && exports.problems.is_empty());
}

#[test]
fn a_cut_export_waits_while_next_runs() {
    for at in Cut::POINTS {
        let pair = Pair::filled();
        let store = pair.next.join("document-store");
        let cut = Cut::new(pair.base.join("out"), &store, at);
        let lock = File::create(pair.next.join("native-instance.lock")).unwrap();
        lock.try_lock().unwrap();
        let (before, exported) = (files(&pair.next), cut.files());
        let mut exports = Recovered::default();
        let notice = pair.run_exports(plenty, &mut exports).unwrap();
        assert_eq!(notice, Some(Notice::Later));
        assert!(exports.kept.is_empty() && exports.problems.is_empty());
        assert_eq!((files(&pair.next), cut.files()), (before, exported), "{at}");
        // A child that another test starts just now shares the file until its exec.
        lock.unlock().unwrap();
        drop(lock);
        assert!(pair.run().unwrap());
        assert_eq!(cut.files(), cut.settled(), "{at}");
    }
}

/// The record that a backup brings back is of an export that was settled long ago.
#[test]
fn a_backup_of_next_with_a_cut_export_brings_nothing_twice() {
    for at in Cut::POINTS {
        let pair = Pair::filled();
        let store = pair.next.join("document-store");
        let cut = Cut::new(pair.base.join("out"), &store, at);
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        assert!(pair.run().unwrap());
        let work = work_in(&pair.root);
        copy_tree(&backup, &pair.next);
        // Only the export record, which is settled after the move, stays aside for the notice.
        let Some(Notice::Moved(left)) = pair.run_with(plenty).unwrap() else {
            panic!("{at}");
        };
        assert_eq!(left.len(), 1, "{at}");
        assert!(pair.asides().contains(&left[0]), "{at}");
        assert_eq!(work_in(&pair.root), work, "{at}");
        assert_eq!(cut.files(), cut.settled(), "{at}");
    }
}

#[test]
fn a_store_that_cannot_open_takes_nothing_in() {
    for point in ["store-read", "store-folder-read"] {
        let pair = Pair::filled();
        let before = files(&pair.next);
        hooks::on(point, || Err(io::ErrorKind::PermissionDenied.into()));
        let notice = pair.run_with(plenty);
        hooks::clear();
        assert_eq!(notice.unwrap(), Some(Notice::Later), "{point}");
        assert_eq!(files(&pair.next), before);
        assert!(!pair.board().exists());
        pair.run().unwrap();
        pair.assert_moved(&before);
    }
}

/// The start sets the unreadable store aside and goes on with an empty one.
#[test]
fn work_that_is_on_its_way_waits_for_a_store_that_cannot_be_read() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    hooks::on("next-committed", || Err(io::ErrorKind::StorageFull.into()));
    assert!(pair.run().is_err());
    hooks::clear();
    let build = ReleaseTag::parse_version("0.0.1-nightly.20261220.2").unwrap();
    hooks::on("store-read", || Err(io::ErrorKind::PermissionDenied.into()));
    let notice = pair.run_with(plenty);
    let started = Chosen::find_in(&pair.profile, None, &pair.state)
        .and_then(|chosen| prepare_in(&pair.profile, chosen, &build, plenty))
        .map(|(_, finish)| finish());
    hooks::clear();
    assert_eq!(notice.unwrap(), Some(Notice::Later));
    // The session ends and lets go of its store.
    drop(started.unwrap());
    assert!(files(&pair.root).is_empty());
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

/// The folder comes back at the end of the start, under the ids it had.
#[test]
fn work_gets_new_ids_while_a_folder_of_the_store_is_set_aside() {
    let pair = Pair::filled();
    working_copy(&pair.root, "book", &pair.base.join("ours.pdf"));
    fs::rename(
        pair.root.join("documents"),
        pair.root.join("documents.unread-01234567"),
    )
    .unwrap();
    assert!(pair.run().unwrap());
    let ids = fsio::list(&pair.root.join("documents")).unwrap();
    assert_eq!(ids.len(), 2);
    assert!(!ids.iter().any(|id| id == "book" || id == "board"));
}

#[test]
fn next_used_again_after_the_move_moves_again() {
    let pair = Pair::filled();
    assert!(pair.run().unwrap());
    let board = pair.next.join("Whiteboards").join(BOARD);
    write(&board, b"%PDF-1.7 a later drawing");
    assert!(pair.run().unwrap());
    let moved = pair.profile.join("Whiteboards").join(BOARD_2);
    assert_eq!(fs::read(moved).unwrap(), b"%PDF-1.7 a later drawing");
    assert_eq!(fs::read(pair.board()).unwrap(), b"%PDF-1.7 drawn by hand");
    assert_eq!(pair.asides().len(), 2);
    assert_eq!(pair.records().len(), 2);
}

#[test]
fn an_empty_profile_moves_without_a_word() {
    let pair = Pair::new();
    assert!(!pair.run().unwrap());
    assert!(!pair.next.exists());
    assert_eq!(pair.asides().len(), 1);
}

/// A backup brings back the profile and the old folder, but not the store, which lies elsewhere.
#[test]
fn the_old_folder_outlives_a_store_that_was_lost() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    assert!(pair.run().unwrap());
    let aside = pair.asides()[0].clone();
    take_models_from(&pair.next, &pair.profile).unwrap();
    fs::remove_dir_all(pair.root.parent().unwrap()).unwrap();
    // The move was years ago.
    let mut record = pair.records().remove(0);
    record["movedAt"] = json!(0);
    record["models"] = json!(false);
    let name = format!("next-{}.json", record["id"].as_str().unwrap());
    let path = pair.profile.join("native-migration").join(name);
    fs::write(path, record.to_string()).unwrap();
    for _ in 0..2 {
        assert_eq!(pair.run_with(plenty).unwrap(), None);
        take_models_from(&pair.next, &pair.profile).unwrap();
        assert_eq!(files(&aside), before);
    }
    // Under its old name the folder moves again, with everything in it.
    fs::rename(&aside, &pair.next).unwrap();
    assert!(pair.run().unwrap());
    let book = pair.root.join("documents/book/r2.pdf");
    assert_eq!(fs::read(book).unwrap(), b"first bytes + interrupted append");
    assert!(pair.root.join("documents/board").is_dir());
    assert!(pair.refused().is_empty());
}

fn copy_tree(from: &Path, to: &Path) {
    for (name, bytes) in files(from) {
        write(&to.join(name), &bytes);
    }
}

/// The backup is from before the move, so nothing in it names an import.
#[test]
fn a_backup_of_next_does_not_bring_work_the_store_has_taken_in() {
    for profile_too in [false, true] {
        let pair = Pair::filled();
        // This board's name is taken here, so it moves under another one.
        let taken = pair.next.join("Whiteboards/plan.pdf");
        write(&taken, b"%PDF-1.7 theirs");
        write(&pair.profile.join("Whiteboards/plan.pdf"), b"%PDF-1.7 ours");
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup.join("next"));
        copy_tree(&pair.profile, &backup.join("profile"));
        assert!(pair.run().unwrap());
        // The user goes on: one board changes, one document and the window are closed.
        let plan = pair.profile.join("Whiteboards/plan (2).pdf");
        fs::write(plan, b"%PDF-1.7 drawn further").unwrap();
        let session = Store::open(&pair.root).unwrap();
        let book = DocumentDirectory::open(&session, "book").unwrap();
        book.remove().unwrap();
        Checkpoints::new(session).remove("w-next").unwrap();
        let store = work_in(&pair.root);
        let boards = files(&pair.profile.join("Whiteboards"));
        copy_tree(&backup.join("next"), &pair.next);
        if profile_too {
            fs::remove_dir_all(&pair.profile).unwrap();
            copy_tree(&backup.join("profile"), &pair.profile);
        }
        assert_eq!(pair.run().unwrap(), profile_too);
        assert!(!pair.next.exists());
        assert_eq!(pair.asides().len(), 2);
        assert!(!pair.root.join("documents/book").exists());
        assert!(!pair.root.join("workspaces/w-next.json").exists());
        let now = files(&pair.profile.join("Whiteboards"));
        if profile_too {
            // The boards came back where the documents in the store look for them.
            assert_eq!(now.len(), 3);
            assert_eq!(now[Path::new("plan (2).pdf")], b"%PDF-1.7 theirs");
            assert_eq!(now[Path::new(BOARD)], b"%PDF-1.7 drawn by hand");
            // The board is a new file, which the draft in the store does not fit. So the draft
            // came again, for this one.
            let ids = fsio::list(&pair.root.join("documents")).unwrap();
            assert_eq!(ids.len(), 3);
            assert_eq!(pair.refused(), ["board"]);
        } else {
            assert_eq!(now, boards);
            assert_eq!(work_in(&pair.root), store);
        }
        assert!(!pair.run().unwrap());
    }
}

/// A store that came back from a backup of its own can hold the record of the import but not all
/// it brought.
#[test]
fn what_the_store_lost_comes_again_from_a_backup_of_next() {
    for lost in [
        "documents/book",
        "documents/board",
        "documents/board/manifest.json",
        "documents/book/r2.pdf",
        "workspaces/w-next.json",
        "signed-originals/book.json",
    ] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        let before = work_in(&pair.root);
        fsio::remove(&pair.root.join(lost)).unwrap();
        copy_tree(&backup, &pair.next);
        assert_eq!(pair.run().unwrap(), !lost.starts_with("signed"), "{lost}");
        let after = work_in(&pair.root);
        let ids = fsio::list(&pair.root.join("documents")).unwrap();
        if ["documents/board/manifest.json", "documents/book/r2.pdf"].contains(&lost) {
            // Half of it is still there, so the whole one comes beside it.
            assert_eq!(ids.len(), 4, "{lost}");
        } else {
            assert_eq!(ids.len(), 3, "{lost}");
            // The original of the lost book is still protected here, so the book gets a new id.
            let kept = |name: &&PathBuf| !(lost == "documents/book" && name.starts_with(lost));
            for name in before.keys().filter(kept) {
                assert_eq!(after.get(name), before.get(name), "{lost}: {name:?}");
            }
        }
        let fine = ids.len() - pair.refused().len();
        assert!(fine >= 3 || lost.ends_with("manifest.json"), "{lost}");
        assert!(!pair.run().unwrap(), "{lost}");
        // All of it is there now, so the next backup brings nothing.
        copy_tree(&backup, &pair.next);
        assert!(!pair.run().unwrap(), "{lost}");
        assert_eq!(work_in(&pair.root), after, "{lost}");
    }
}

/// Every start gives a window a new name and removes the old record.
#[test]
fn a_window_counts_as_here_only_while_its_successor_is() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    let windows = pair.root.join("workspaces");
    let checkpoints = || Checkpoints::new(Store::open(&pair.root).unwrap());
    let go_on = |from: &str, to: &str| {
        let record = |name: &str| windows.join(format!("{name}.json"));
        fs::copy(record(from), record(to)).unwrap();
        checkpoints().hand_over(from, &[to.to_owned()]).unwrap();
        assert!(!record(from).exists());
    };
    go_on("w-next", "window-a");
    go_on("window-a", "window-b");
    copy_tree(&backup, &pair.next);
    assert!(!pair.run().unwrap());
    assert_eq!(fsio::list(&windows).unwrap().len(), 2);
    // A partly restored store has what the record says, but not the window it names.
    fs::remove_file(windows.join("window-b.json")).unwrap();
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    let names = fsio::list(&windows).unwrap();
    assert_eq!(names.len(), 2);
    let again = names.iter().find(|name| *name != "w-own.json").unwrap();
    go_on(again.strip_suffix(".json").unwrap(), "window-c");
    checkpoints().remove("window-c").unwrap();
    copy_tree(&backup, &pair.next);
    assert!(!pair.run().unwrap());
    assert_eq!(fsio::list(&windows).unwrap(), ["w-own.json"]);
}

#[test]
fn a_document_that_lost_its_manifest_was_not_closed_by_the_user() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    let book = pair.root.join("documents/book");
    fs::remove_file(book.join("manifest.json")).unwrap();
    let store = Store::open(&pair.root).unwrap();
    // What is left of it can be work, until a folder is all there is.
    DocumentDirectory::remove_leftover(&store, "book").unwrap();
    assert!(book.join("r2.pdf").is_file());
    for name in fsio::list(&book).unwrap() {
        fs::remove_file(book.join(name)).unwrap();
    }
    DocumentDirectory::remove_leftover(&store, "book").unwrap();
    assert!(!book.exists());
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    assert!(book.join("manifest.json").is_file());
}

/// The file that held everything can come back from a backup without it.
#[test]
fn a_document_that_a_start_cleaned_up_was_not_closed_by_the_user() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    let store = Store::open(&pair.root).unwrap();
    DocumentDirectory::remove_leftover(&store, "book").unwrap();
    assert!(!pair.root.join("documents/book").exists());
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    let documents = pair.root.join("documents");
    let ids = fsio::list(&documents).unwrap();
    assert_eq!(ids.len(), 3);
    let again = ids
        .iter()
        .find(|id| !["board", "own"].contains(&id.as_str()));
    let bytes = fs::read(documents.join(again.unwrap()).join("r2.pdf")).unwrap();
    assert_eq!(bytes, b"first bytes + interrupted append");
}

/// An import whose copy waits in the staging folder, after Next's profile was set aside.
fn committed() -> (Pair, BTreeMap<PathBuf, Vec<u8>>, PathBuf) {
    let pair = Pair::filled();
    let before = files(&pair.next);
    hooks::on("next-committed", || Err(io::ErrorKind::StorageFull.into()));
    assert!(pair.run().is_err());
    hooks::clear();
    let staging = pair.root.with_file_name("next-import");
    let staged = staging.join(&fsio::list(&staging).unwrap()[0]);
    (pair, before, staged)
}

#[test]
fn a_copy_that_was_lost_before_it_arrived_is_made_again() {
    for lost in [
        "",
        "workspaces",
        "next-imports",
        "signed-originals/book.json",
        "documents/book/r2.pdf",
    ] {
        let (pair, before, staged) = committed();
        fsio::remove(&staged.join(lost)).unwrap();
        assert!(pair.run().unwrap(), "{lost}");
        pair.assert_moved(&before);
    }
}

/// Whiteboards are not staged, so only the record can tell that one is gone.
#[test]
fn a_whiteboard_that_was_lost_before_its_draft_arrived_comes_again() {
    let (pair, before, staged) = committed();
    fs::remove_file(pair.board()).unwrap();
    assert!(staged.join("documents/board/manifest.json").is_file());
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);

    let (pair, _, _) = committed();
    fs::write(pair.board(), b"%PDF").unwrap();
    assert!(pair.run().unwrap());
    let again = pair.board().with_file_name(BOARD_2);
    assert_eq!(fs::read(&again).unwrap(), b"%PDF-1.7 drawn by hand");
    assert_eq!(pair.manifest("board").destination, Some(text(&again)));
    assert!(pair.refused().is_empty());
}

#[test]
fn only_the_whole_record_of_this_import_shows_that_it_arrived() {
    for damage in ["empty", "torn", "another import", "a folder"] {
        for staged_too in [true, false] {
            let (pair, before, staged) = committed();
            let name = format!(
                "next-imports/{}.json",
                pair.records()[0]["id"].as_str().unwrap()
            );
            let mut other = json(&staged.join(&name));
            other["id"] = json!("0123456789abcdef");
            for list in [
                "files",
                "documents",
                "windows",
                "facts",
                "contents",
                "boards",
            ] {
                other[list] = json!({});
            }
            let record = pair.root.join(&name);
            match damage {
                "empty" => write(&record, b""),
                "torn" => write(&record, b"{ torn"),
                "a folder" => fs::create_dir_all(&record).unwrap(),
                _ => write(&record, other.to_string().as_bytes()),
            }
            if !staged_too {
                fs::remove_dir_all(&staged).unwrap();
                // Without the old folder nothing says that the work arrived.
                let aside = pair.asides()[0].clone();
                let elsewhere = pair.base.join("elsewhere");
                fs::rename(&aside, &elsewhere).unwrap();
                let notice = pair.run_with(plenty).unwrap();
                assert_eq!(notice, Some(Notice::Unfinished(aside.clone())), "{damage}");
                fs::rename(&elsewhere, &aside).unwrap();
            }
            assert!(pair.run().unwrap(), "{damage}");
            pair.assert_moved(&before);
        }
    }
}

/// The receipt could not be written after everything was in its place, and the user went on.
#[test]
fn work_that_arrived_does_not_come_again_after_the_user_went_on() {
    let (pair, _, _) = committed();
    assert!(pair.run().unwrap());
    let mut receipt = pair.records().remove(0);
    receipt["placed"] = json!(false);
    let name = format!("next-{}.json", receipt["id"].as_str().unwrap());
    let path = pair.profile.join("native-migration").join(name);
    fs::write(path, receipt.to_string()).unwrap();
    let windows = pair.root.join("workspaces");
    fs::copy(windows.join("w-next.json"), windows.join("window-a.json")).unwrap();
    let session = Store::open(&pair.root).unwrap();
    DocumentDirectory::remove_leftover(&session, "book").unwrap();
    // The file that held all of the document.
    fs::write(pair.base.join("book.pdf"), b"%PDF-1.7 saved").unwrap();
    Checkpoints::new(session)
        .hand_over("w-next", &["window-a".to_owned()])
        .unwrap();
    fs::write(pair.board(), b"%PDF-1.7 drawn further").unwrap();
    let store = work_in(&pair.root);
    assert!(!pair.run().unwrap());
    assert_eq!(pair.records()[0]["placed"], true);
    assert_eq!(work_in(&pair.root), store);
    assert_eq!(pair.asides().len(), 1);
}

/// The second import only brings the book, because the rest is here. Then that gets lost too.
#[test]
fn what_an_earlier_import_brought_has_to_be_there_when_the_next_one_arrives() {
    for held in ["documents/board", "workspaces/w-next.json"] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        assert!(pair.run().unwrap());
        fs::remove_dir_all(pair.root.join("documents/book")).unwrap();
        copy_tree(&backup, &pair.next);
        hooks::on("next-committed", || Err(io::ErrorKind::StorageFull.into()));
        assert!(pair.run().is_err());
        hooks::clear();
        fsio::remove(&pair.root.join(held)).unwrap();
        assert!(pair.run().unwrap(), "{held}");
        let count = |dir: &str| fsio::list(&pair.root.join(dir)).unwrap().len();
        assert_eq!(count("documents"), 3, "{held}");
        assert_eq!(count("workspaces"), 2, "{held}");
        assert!(pair.records().iter().all(|record| record["placed"] == true));
    }
}

#[test]
fn work_that_did_not_arrive_is_told_until_its_folder_is_back() {
    let (pair, before, staged) = committed();
    fs::remove_file(staged.join("documents/book/r2.pdf")).unwrap();
    let kept = files(&staged);
    let aside = pair.asides()[0].clone();
    let elsewhere = pair.base.join("elsewhere");
    fs::rename(&aside, &elsewhere).unwrap();
    for _ in 0..2 {
        let notice = pair.run_with(plenty).unwrap();
        assert_eq!(notice, Some(Notice::Unfinished(aside.clone())));
        assert_eq!(files(&staged), kept);
        assert_eq!(pair.records()[0]["placed"], false);
    }
    fs::rename(&elsewhere, &aside).unwrap();
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

#[test]
fn new_work_of_next_moves_beside_an_import_that_did_not_arrive() {
    let (pair, _, staged) = committed();
    fs::remove_file(staged.join("documents/book/r2.pdf")).unwrap();
    let kept = files(&staged);
    let aside = pair.asides()[0].clone();
    fs::rename(&aside, pair.base.join("elsewhere")).unwrap();
    write(
        &pair.next.join("Whiteboards/later.pdf"),
        b"%PDF-1.7 a later drawing",
    );
    write(&pair.next.join("diary.txt"), b"keep this");
    let import = run_in(
        &pair.next,
        &pair.profile,
        &mut Chosen::find_in(&pair.profile, None, &pair.state).unwrap(),
        plenty,
        &mut Exports::default(),
    )
    .unwrap();
    assert!(
        !import.ready,
        "a folder notice cannot confirm the unfinished import"
    );
    let Some(Notice::Moved(folders)) = import.notice else {
        panic!("expected the saved folder")
    };
    assert_eq!(folders.len(), 1);
    assert!(folders[0].join("diary.txt").is_file());
    acknowledge(&pair.profile, &folders);
    let later = pair.profile.join("Whiteboards/later.pdf");
    assert_eq!(fs::read(later).unwrap(), b"%PDF-1.7 a later drawing");
    assert_eq!(files(&staged), kept);
    let notice = pair.run_with(plenty).unwrap();
    assert_eq!(notice, Some(Notice::Unfinished(aside)));
}

/// A document whose first save was cut short. No app opens it, so its folder is named.
#[test]
fn work_without_a_manifest_moves_and_is_named() {
    // A start of Next that keeps the work from Electron leaves an empty manifest.
    for marked in [false, true] {
        let pair = Pair::filled();
        let cut = pair.next.join("document-store/documents/cut/r1.pdf");
        write(&cut, b"%PDF-1.7 cut");
        if marked {
            write(&cut.with_file_name("manifest.json"), b"");
        }
        assert!(pair.run().unwrap());
        assert_eq!(pair.records()[0]["left"], json!(["documents/cut"]));
        let here = pair.root.join("documents/cut/r1.pdf");
        assert_eq!(fs::read(here).unwrap(), b"%PDF-1.7 cut");
    }
}

#[test]
fn a_draft_that_comes_again_gets_the_whiteboard_it_was_made_for() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    fs::write(pair.board(), b"%PDF-1.7 drawn further").unwrap();
    fs::remove_dir_all(pair.root.join("documents/board")).unwrap();
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    assert_eq!(fs::read(pair.board()).unwrap(), b"%PDF-1.7 drawn further");
    let again = pair.board().with_file_name(BOARD_2);
    assert_eq!(fs::read(&again).unwrap(), b"%PDF-1.7 drawn by hand");
    assert!(pair.refused().is_empty());
    assert_eq!(pair.manifest("board").destination, Some(text(&again)));
}

/// The draft in the store stays, but its whiteboard has other pages now. So it is no reason to leave the
/// work out: it comes again, with the whiteboard it was made on.
#[test]
fn a_draft_whose_whiteboard_changed_does_not_count_as_here() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    let documents = pair.root.join("documents");
    let earlier = files(&documents.join("board"));
    fs::write(pair.board(), b"%PDF-1.7 drawn further").unwrap();
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    assert_eq!(files(&documents.join("board")), earlier);
    let again = pair.board().with_file_name(BOARD_2);
    assert_eq!(fs::read(&again).unwrap(), b"%PDF-1.7 drawn by hand");
    let place = Some(text(&again));
    let ids = fsio::list(&documents).unwrap();
    let on_it = ids
        .iter()
        .filter(|id| pair.manifest(id).destination == place);
    assert_eq!(on_it.count(), 1, "{ids:?}");
    assert_eq!(pair.refused(), ["board"]);
}

#[test]
fn only_a_file_counts_as_a_whiteboard_that_is_here() {
    let folder = |board: &Path| write(&board.join("inner.txt"), b"theirs");
    #[cfg(unix)]
    let link = |board: &Path| std::os::unix::fs::symlink("nothing", board).unwrap();
    let cases: &[&dyn Fn(&Path)] = &[
        &folder,
        #[cfg(unix)]
        &link,
    ];
    for replace in cases {
        let pair = Pair::new();
        write(&pair.next.join("Whiteboards").join(BOARD), b"%PDF-1.7 mine");
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        fs::remove_file(pair.board()).unwrap();
        replace(&pair.board());
        copy_tree(&backup, &pair.next);
        assert!(pair.run().unwrap());
        let again = pair.board().with_file_name(BOARD_2);
        assert_eq!(fs::read(&again).unwrap(), b"%PDF-1.7 mine");
        assert!(!pair.board().is_file());
    }
}

/// Nothing records the content of this revision, and its length is the same.
#[test]
fn a_revision_that_only_differs_in_its_bytes_is_other_work() {
    let pair = Pair::new();
    let store = pair.next.join("document-store");
    working_copy(&store, "book", &pair.base.join("book.pdf"));
    let path = store.join("documents/book/manifest.json");
    let mut manifest = json(&path);
    manifest["current"]
        .as_object_mut()
        .unwrap()
        .remove("witness");
    write(&path, manifest.to_string().as_bytes());
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    copy_tree(&backup, &pair.next);
    let revision = pair.next.join("document-store/documents/book/r2.pdf");
    fs::write(&revision, b"other bytes + interrupted append").unwrap();
    assert!(pair.run().unwrap());
    let contents: BTreeSet<_> = files(&pair.root.join("documents"))
        .into_iter()
        .filter(|(name, _)| name.ends_with("r2.pdf"))
        .map(|(_, bytes)| bytes)
        .collect();
    assert_eq!(contents.len(), 2);
}

/// Skipping is only for the very same work: after one more change in Next all of it moves.
#[test]
fn a_backup_of_next_that_was_used_again_moves() {
    for file in [
        "Whiteboards/new.pdf",
        "document-store/documents/book/drafts-later.json",
        "document-store/workspaces/w-later.json",
    ] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        copy_tree(&backup, &pair.next);
        write(&pair.next.join(file), b"{}");
        assert!(pair.run().unwrap(), "{file}");
        // Beside what is there, under ids of its own.
        let ids = fsio::list(&pair.root.join("documents")).unwrap();
        assert_eq!(ids.len(), 5, "{file}");
    }
}

#[test]
fn a_backup_of_next_moves_again_when_the_store_is_gone_or_its_record_is_torn() {
    for (torn, dated) in [(false, true), (true, true), (false, false)] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        if torn {
            let records = pair.root.join("next-imports");
            for name in fsio::list(&records).unwrap() {
                fs::write(records.join(name), b"{ torn").unwrap();
            }
        } else {
            fs::remove_dir_all(&pair.root).unwrap();
        }
        if !dated {
            put(&pair.board(), DRAWN, SystemTime::now());
        }
        copy_tree(&backup, &pair.next);
        assert!(pair.run().unwrap());
        let ids = fsio::list(&pair.root.join("documents")).unwrap();
        assert_eq!(ids.len(), if torn { 5 } else { 2 });
        let refused = pair.refused();
        let records = pair.records();
        let left: Vec<_> = records.iter().map(|record| &record["left"]).collect();
        if dated {
            // The board of the first move is still here with its date, so the draft opens on it.
            assert!(refused.is_empty());
            assert!(left.iter().all(|left| **left == json!([])));
        } else {
            // This board is another version of the file, so the draft is kept but not opened.
            assert_eq!(refused.len(), 1);
            assert!(left.contains(&&json!([format!("documents/{}", refused[0])])));
        }
    }
}

const DRAWN: &[u8] = b"%PDF-1.7 drawn by hand";

/// A new file with this date in the place of the one at `path`.
fn put(path: &Path, bytes: &[u8], date: SystemTime) {
    fs::remove_file(path).unwrap();
    fs::write(path, bytes).unwrap();
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(date).unwrap();
}

#[test]
fn a_draft_opens_on_no_whiteboard_of_another_size_or_date() {
    let pair = Pair::filled();
    pair.run().unwrap();
    let board = pair.board();
    let date = fs::metadata(&board).unwrap().modified().unwrap();
    put(&board, DRAWN, date);
    assert!(pair.refused().is_empty());
    assert_eq!(pair.recover_board(), Ok(()));
    let stored = work_in(&pair.root);
    put(&board, DRAWN, date - Duration::from_secs(2));
    assert_eq!(pair.refused(), ["board"]);
    assert_eq!(pair.recover_board(), Err(Unrecovered::OtherPages));
    put(&board, b"%PDF-1.7 drawn by hand, and more", date);
    assert_eq!(pair.refused(), ["board"]);
    assert_eq!(pair.recover_board(), Err(Unrecovered::OtherPages));
    assert_eq!(work_in(&pair.root), stored);
}

/// Recovery compares the identity of a large file with the journal, and a copy has another one.
#[test]
fn a_large_whiteboard_recovers_from_its_interrupted_save_after_the_move() {
    use crate::store::replace;
    let pair = Pair::new();
    let from = pair.next.join("Whiteboards");
    let backup = from.join(format!("{BOARD}.bak-0123456789abcdef"));
    write(&from.join(BOARD), &vec![b'n'; 300 * 1024]);
    write(&backup, &vec![b'o'; 300 * 1024]);
    let snapshot = |path: &Path| replace::snapshot_json(&replace::capture(path).unwrap());
    let journal = json!({"version": 1, "sourcePath": text(&from.join("gone.tmp")),
        "destinationPath": text(&from.join(BOARD)), "backupPath": text(&backup),
        "destinationSnapshot": snapshot(&backup), "sourceSnapshot": snapshot(&from.join(BOARD))});
    write(
        &from.join(format!("{BOARD}.evb-atomic-replace.json")),
        journal.to_string().as_bytes(),
    );
    assert!(pair.run().unwrap());
    assert!(replace::recover(&pair.board()).unwrap());
    let boards = pair.profile.join("Whiteboards");
    assert_eq!(fsio::list(&boards).unwrap(), [BOARD]);
    assert_eq!(fs::read(pair.board()).unwrap(), vec![b'n'; 300 * 1024]);
}

fn next_notes(pair: &Pair) -> io::Result<Vec<Notice>> {
    let mut notes = Vec::new();
    completion_at(
        || Ok(pair.next.clone()),
        &pair.profile,
        &pair.root,
        None,
        || Some(NextApp::Installed(pair.base.join("Next"))),
        |notice| notes.push(notice),
    )
    .now_or_never()
    .unwrap()?;
    Ok(notes)
}

fn complete(pair: &Pair) -> io::Result<bool> {
    Ok(next_notes(pair)?.iter().any(|note| {
        matches!(
            note,
            Notice::Complete {
                advice: Some(_),
                ..
            }
        )
    }))
}

fn show_completion(pair: &Pair) {
    let notes = next_notes(pair).unwrap();
    assert!(!notes.is_empty());
    for note in notes {
        let Notice::Complete { marks, .. } = note else {
            panic!("unexpected notice")
        };
        completion_shown(&marks);
    }
}

#[test]
fn a_missing_installation_gets_only_the_move_notice() {
    let pair = Pair::filled();
    pair.run_with(plenty).unwrap();
    let mut notes = Vec::new();
    block_on(completion_at(
        || Ok(pair.next.clone()),
        &pair.profile,
        &pair.root,
        None,
        || Some(NextApp::Missing),
        |note| notes.push(note),
    ))
    .unwrap();
    assert!(matches!(
        notes.as_slice(),
        [Notice::Complete { advice: None, .. }]
    ));
}

#[test]
fn a_blocked_installation_check_does_not_hold_back_the_move() {
    use std::sync::mpsc;
    let pair = Pair::filled();
    pair.run_with(plenty).unwrap();
    std::thread::scope(|scope| {
        let (send, notices) = mpsc::channel();
        let (checking, started) = mpsc::channel();
        let (release, wait) = mpsc::channel::<()>();
        let work = &pair;
        scope.spawn(move || {
            block_on(completion_at(
                || Ok(work.next.clone()),
                &work.profile,
                &work.root,
                None,
                || {
                    // This drive gives no answer until the reader has seen the notice.
                    checking.send(()).unwrap();
                    let _ = wait.recv();
                    None
                },
                |note| send.send(note).unwrap(),
            ))
            .unwrap();
        });
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        let Notice::Complete {
            advice: None,
            marks,
        } = notices.try_recv().unwrap()
        else {
            panic!("expected the move confirmation first")
        };
        completion_shown(&marks);
        assert!(matches!(
            next_notes(&pair).unwrap().as_slice(),
            [Notice::Complete {
                advice: Some(_),
                ..
            }]
        ));
        drop(release);
    });
}

#[test]
fn a_held_model_transfer_delays_only_the_advice() {
    use std::sync::mpsc;
    let pair = Pair::filled();
    pair.run_with(plenty).unwrap();
    std::thread::scope(|scope| {
        let (send, notices) = mpsc::channel();
        let (copying, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let work = &pair;
        let worker = scope.spawn(move || {
            hooks::on("next-models", move || {
                copying.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(30)).unwrap();
                Ok(())
            });
            block_on(completion_at(
                || Ok(work.next.clone()),
                &work.profile,
                &work.root,
                None,
                || Some(NextApp::Installed(work.base.join("Next"))),
                |note| send.send(note).unwrap(),
            ))
            .unwrap();
        });
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        let Notice::Complete {
            advice: None,
            marks,
        } = notices.try_recv().unwrap()
        else {
            panic!("the move must be confirmed before the models arrive")
        };
        completion_shown(&marks);
        assert!(notices.try_recv().is_err());
        release.send(()).unwrap();
        worker.join().unwrap();
        let Notice::Complete {
            advice: Some(NextApp::Installed(_)),
            marks,
        } = notices.try_recv().unwrap()
        else {
            panic!("only the advice should follow the transfer")
        };
        completion_shown(&marks);
        assert!(notices.try_recv().is_err());
    });
    assert!(next_notes(&pair).unwrap().is_empty());
}

#[test]
fn an_unread_folder_from_an_older_import_does_not_silence_a_clean_move() {
    let pair = Pair::filled();
    write(&pair.next.join("diary.txt"), b"mine");
    let Some(Notice::Moved(folders)) = pair.run_with(plenty).unwrap() else {
        panic!("expected a folder notice")
    };
    assert_eq!(folders, pair.asides());
    write(&pair.next.join("Whiteboards/new.pdf"), b"%PDF-1.7 new");
    assert_eq!(
        pair.run_with(plenty).unwrap(),
        Some(Notice::Moved(folders.clone()))
    );
    let (read, wait) = futures::channel::oneshot::channel();
    let (send, notices) = std::sync::mpsc::channel();
    let mut finish = std::pin::pin!(completion_at(
        || Ok(pair.next.clone()),
        &pair.profile,
        &pair.root,
        Some(wait),
        || Some(NextApp::Installed(pair.base.join("Next"))),
        |note| send.send(note).unwrap(),
    ));
    assert!(finish.as_mut().now_or_never().is_none());
    assert!(matches!(
        notices.try_recv(),
        Ok(Notice::Complete { advice: None, .. })
    ));
    assert!(notices.try_recv().is_err());
    acknowledge(&pair.profile, &folders);
    read.send(()).unwrap();
    finish.now_or_never().unwrap().unwrap();
    assert!(matches!(
        notices.try_recv(),
        Ok(Notice::Complete {
            advice: Some(_),
            ..
        })
    ));
}

#[test]
fn each_clean_import_is_reported_even_when_older_work_blocks_advice() {
    let pair = Pair::filled();
    let saved = pair.base.join("saved.pdf");
    for board in [None, Some("second.pdf"), Some("third.pdf")] {
        if let Some(board) = board {
            write(
                &pair.next.join("Whiteboards").join(board),
                b"%PDF-1.7 a new drawing",
            );
        }
        let blocked = board == Some("third.pdf");
        if blocked {
            fs::rename(pair.board(), &saved).unwrap();
        }
        assert_eq!(pair.run_with(plenty).unwrap(), Some(Notice::Moved(vec![])));
        let notes = next_notes(&pair).unwrap();
        assert!(matches!(
            notes.first(),
            Some(Notice::Complete { advice: None, .. })
        ));
        assert_eq!(complete(&pair).unwrap(), !blocked);
        show_completion(&pair);
        assert!(next_notes(&pair).unwrap().is_empty());
    }
    // Restore the original with its modification time so the draft opens again.
    fs::rename(saved, pair.board()).unwrap();
    assert!(pair.refused().is_empty());
    assert!(matches!(
        next_notes(&pair).unwrap().as_slice(),
        [Notice::Complete {
            advice: Some(_),
            ..
        }]
    ));
    show_completion(&pair);
    assert!(next_notes(&pair).unwrap().is_empty());
}

#[gpui::test]
fn a_settled_import_waits_for_a_usable_start(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{self, StateSummary, test_support};
    let pair = std::rc::Rc::new(Pair::filled());
    assert!(pair.run().unwrap());
    for _ in 0..3 {
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            let work = pair.clone();
            update::after_next_import(cx, move |_| show_completion(&work));
            update::card_shown(cx);
        });
        assert!(complete(&pair).unwrap());
    }
    cx.update(update::window_painted);
    assert!(!complete(&pair).unwrap());
}

#[test]
fn completion_requires_a_move_and_is_remembered_only_after_paint() {
    let pair = Pair::new();
    fs::remove_dir(&pair.next).unwrap();
    assert_eq!(pair.run_with(plenty).unwrap(), None);
    assert!(!complete(&pair).unwrap());
    assert!(pair.records().is_empty());
    write(&pair.next.join("diary.txt"), b"mine");
    assert!(pair.run().unwrap());
    assert!(!complete(&pair).unwrap());
    let pair = Pair::filled();
    assert!(pair.run().unwrap());
    assert_eq!(pair.records()[0]["appRemoved"], true);
    assert!(complete(&pair).unwrap());
    assert!(complete(&pair).unwrap());
    fs::create_dir(&pair.next).unwrap();
    assert!(!complete(&pair).unwrap());
    fs::remove_dir(&pair.next).unwrap();
    show_completion(&pair);
    assert!(!complete(&pair).unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn finding_next_never_moves_a_shared_or_private_app() {
    let pair = Pair::filled();
    let shared = pair.base.join("Applications");
    let private = pair.base.join("home/Applications");
    let find = || evb_updater::successor::next_bundle_in([private.clone(), shared.clone()]);
    assert_eq!(find(), None);
    for folder in [&shared, &private] {
        let app = folder.join("EVB Viewer Next.app");
        write(
            &app.join("Contents/Info.plist"),
            br#"<plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>com.evb.viewer.next</string>
            <key>CFBundleExecutable</key><string>app</string>
            <key>CFBundleShortVersionString</key><string>0.2.0</string>
            </dict></plist>"#,
        );
        write(&app.join("notes"), b"mine");
        assert_eq!(find(), Some(app));
    }
    assert!(pair.run().unwrap());
    assert!(complete(&pair).unwrap());
    for folder in [&shared, &private] {
        assert_eq!(
            fs::read(folder.join("EVB Viewer Next.app/notes")).unwrap(),
            b"mine"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_copy_hidden_by_the_old_release_is_only_reported() {
    use std::os::unix::fs::MetadataExt as _;
    let pair = Pair::filled();
    pair.run().unwrap();
    let hidden = pair.base.join(".com.evb.viewer.next.removed-0");
    let record = pair.profile.join("native-migration/next-app-removed");
    write(&hidden.join("notes"), b"mine");
    let metadata = hidden.metadata().unwrap();
    let folder = json!({"inode":metadata.ino(), "created":metadata.created().unwrap()});
    write(
        &record,
        json!({"aside":hidden,"folder":folder})
            .to_string()
            .as_bytes(),
    );
    for _ in 0..2 {
        assert_eq!(pair.run_with(plenty).unwrap(), None);
        assert_eq!(previous_removal(&pair.profile).as_ref(), Some(&hidden));
        assert_eq!(fs::read(hidden.join("notes")).unwrap(), b"mine");
        assert!(record.exists());
    }
    fs::rename(&hidden, pair.base.join("original")).unwrap();
    fs::create_dir(&hidden).unwrap();
    assert_eq!(previous_removal(&pair.profile), None);
}

type Damage = fn(&Pair);

#[test]
fn completion_waits_unless_the_store_says_that_it_holds_the_work() {
    let empty = |pair: &Pair| {
        fs::remove_dir_all(&pair.root).unwrap();
        fs::create_dir_all(pair.root.join("documents")).unwrap();
    };
    let torn = |pair: &Pair| {
        let records = pair.root.join("next-imports");
        for name in fsio::list(&records).unwrap() {
            fs::write(records.join(name), b"{ torn").unwrap();
        }
    };
    // The listing of the records fails.
    let unreadable = |pair: &Pair| {
        fs::remove_dir_all(pair.root.join("next-imports")).unwrap();
        fs::write(pair.root.join("next-imports"), b"").unwrap();
    };
    let gone = |pair: &Pair| fs::remove_dir_all(&pair.root).unwrap();
    let cases: [(&str, Damage); 4] = [
        ("empty", empty),
        ("gone", gone),
        ("torn", torn),
        ("unreadable", unreadable),
    ];
    for (name, damage) in cases {
        let pair = Pair::filled();
        assert!(pair.run().unwrap());
        damage(&pair);
        assert!(!matches!(complete(&pair), Ok(true)), "{name}");
        // The draft of the user is in the old folder all the time.
        let draft = pair.asides()[0].join("document-store/documents/board");
        assert!(draft.is_dir(), "{name}");
    }
}

/// The record of the import is there, but not all it names.
#[test]
fn completion_waits_while_a_part_of_the_work_is_missing() {
    let board = format!("Whiteboards/{BOARD}");
    for lost in [
        "documents/book",
        "documents/book/r2.pdf",
        "documents/board/manifest.json",
        "workspaces/w-next.json",
        &board,
    ] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        let home = if lost == board {
            &pair.profile
        } else {
            &pair.root
        };
        fsio::remove(&home.join(lost)).unwrap();
        assert!(!complete(&pair).unwrap(), "{lost}");
        // It came again, so nothing is missing any more.
        copy_tree(&backup, &pair.next);
        assert!(pair.run().unwrap(), "{lost}");
        assert!(complete(&pair).unwrap(), "{lost}");
    }
}

#[test]
fn one_unaccounted_import_blocks_completion() {
    let pair = Pair::filled();
    pair.run().unwrap();
    let first = fsio::list(&pair.root.join("next-imports")).unwrap();
    fs::create_dir_all(&pair.next).unwrap();
    write(&pair.next.join("Whiteboards/new.pdf"), b"%PDF-1.7 new");
    pair.run().unwrap();
    let record = pair.root.join("next-imports").join(&first[0]);
    let bytes = fs::read(&record).unwrap();
    fs::remove_file(&record).unwrap();
    assert!(!complete(&pair).unwrap());
    fs::write(&record, bytes).unwrap();
    assert!(complete(&pair).unwrap());
    let records = pair.profile.join("native-migration");
    let missing = format!("next-{}.json", pair.records()[0]["id"].as_str().unwrap());
    fs::remove_file(records.join(missing)).unwrap();
    assert!(!complete(&pair).unwrap());
}

/// What the user closed since the move is not missing, and neither is the work of a backup that
/// was skipped because the store has it under the record of the first import.
#[test]
fn work_the_user_went_on_with_still_counts_as_taken_over() {
    for (closed, again) in [(true, true), (true, false), (false, true), (false, false)] {
        let pair = Pair::filled();
        let backup = pair.base.join("backup");
        copy_tree(&pair.next, &backup);
        pair.run().unwrap();
        let session = Store::open(&pair.root).unwrap();
        if closed {
            let book = DocumentDirectory::open(&session, "book").unwrap();
            book.remove().unwrap();
        } else {
            DocumentDirectory::remove_leftover(&session, "book").unwrap();
            // The file that held all of the document.
            fs::write(pair.base.join("book.pdf"), b"%PDF-1.7 saved").unwrap();
        }
        if again {
            copy_tree(&backup, &pair.next);
            // What only a start cleaned up comes again.
            assert_eq!(pair.run().unwrap(), !closed);
        }
        assert_eq!(pair.records().len(), 1 + usize::from(again));
        assert!(complete(&pair).unwrap());
        for record in pair.records() {
            assert_eq!(record["appRemoved"], true);
        }
    }
}

#[test]
fn completion_waits_while_the_file_of_a_cleaned_up_document_is_gone() {
    let pair = Pair::filled();
    pair.run().unwrap();
    let session = Store::open(&pair.root).unwrap();
    DocumentDirectory::remove_leftover(&session, "book").unwrap();
    assert!(!complete(&pair).unwrap());
    fs::write(pair.base.join("book.pdf"), b"%PDF-1.7 saved").unwrap();
    assert!(complete(&pair).unwrap());
}

#[test]
fn a_document_that_came_again_and_was_lost_blocks_completion() {
    let pair = Pair::filled();
    let backup = pair.base.join("backup");
    copy_tree(&pair.next, &backup);
    pair.run().unwrap();
    let session = Store::open(&pair.root).unwrap();
    DocumentDirectory::remove_leftover(&session, "book").unwrap();
    fs::write(pair.base.join("book.pdf"), b"%PDF-1.7 saved").unwrap();
    copy_tree(&backup, &pair.next);
    assert!(pair.run().unwrap());
    let documents = pair.root.join("documents");
    for id in fsio::list(&documents).unwrap() {
        if !["board", "own"].contains(&id.as_str()) {
            fs::remove_dir_all(documents.join(id)).unwrap();
        }
    }
    assert!(!complete(&pair).unwrap());
}

/// A version that could take the work over but not remove the app wrote neither field.
#[test]
fn a_receipt_without_work_is_read_and_blocks_completion() {
    let (pair, before, _) = committed();
    let mut record = pair.records().remove(0);
    let fields = record.as_object_mut().unwrap();
    assert!(fields.remove("work").is_some() && fields.remove("appRemoved").is_some());
    let name = format!("next-{}.json", record["id"].as_str().unwrap());
    let path = pair.profile.join("native-migration").join(name);
    fs::write(path, record.to_string()).unwrap();
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
    assert!(!complete(&pair).unwrap());
}

/// Documents without a manifest open in no app, so only the notice says where they are.
#[test]
fn completion_waits_until_the_user_was_told_what_is_left_and_where() {
    let pair = Pair::filled();
    let cut = pair.next.join("document-store/documents/cut/r1.pdf");
    write(&cut, b"%PDF-1.7 cut");
    let notice = pair.run_with(plenty).unwrap();
    assert_eq!(notice, Some(Notice::Moved(pair.asides())));
    let id = pair.records()[0]["id"].as_str().unwrap().to_owned();
    write(
        &pair
            .profile
            .join(format!("native-migration/next-{id}.told")),
        b"",
    );
    assert_eq!(pair.run_with(plenty).unwrap(), notice);
    assert!(!complete(&pair).unwrap());
    acknowledge(&pair.profile, &pair.asides());
    let aside = pair.asides()[0].clone();
    let elsewhere = pair.base.join("elsewhere");
    fs::rename(&aside, &elsewhere).unwrap();
    assert!(!complete(&pair).unwrap());
    fs::rename(&elsewhere, &aside).unwrap();
    assert!(complete(&pair).unwrap());
}

#[cfg(unix)]
#[test]
fn an_unreadable_next_profile_blocks_completion() {
    let mut pair = Pair::filled();
    pair.run().unwrap();
    // A link to itself: the system answers with an error that does not mean "not there".
    let circle = pair.base.join("circle");
    std::os::unix::fs::symlink(&circle, &circle).unwrap();
    pair.next = circle.join(crate::version::NEXT_NAME);
    assert!(complete(&pair).is_err());
}

#[test]
fn directory_only_checkpoint_survives_until_native_handoff() {
    let pair = Pair::filled();
    let source = pair.next.join("document-store");
    working_copy(&source, "spare", &pair.base.join("spare.pdf"));
    let bytes =
        br#"{"version":1,"tabs":{"unshown":{"directory":"spare","view":null}},"layout":null}"#;
    write(&source.join("workspaces/directory-only.json"), bytes);
    assert!(pair.run().unwrap());
    assert_eq!(pair.records()[0]["left"], json!([]));
    let path = pair.root.join("workspaces/directory-only.json");
    let checked = inspection::inspect(&pair.root);
    assert!(checked.unread_windows.is_empty());
    assert!(checked.named.contains("spare"));

    // A malformed directory in the same shape is still damaged.
    let broken = pair.root.join("workspaces/broken.json");
    write(
        &broken,
        br#"{"version":1,"tabs":{"t":{"directory":"../outside"}},"layout":null}"#,
    );
    let chosen = Chosen::find_in(&pair.profile, None, &pair.state).unwrap();
    let build = ReleaseTag::parse_version("0.0.1-nightly.20261220.2").unwrap();
    let started = prepare_in(&pair.profile, chosen, &build, plenty)
        .map(|(_, finish)| finish())
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(!broken.exists());
    let store = Store {
        root: pair.root.clone(),
        refused: started.refused.clone().into(),
        owner: None,
    };
    let checkpoints = Checkpoints::new(store);
    let claim = checkpoints.plan_claim().unwrap();
    assert!(claim.taken.iter().any(|owner| owner == "directory-only"));
    assert!(
        claim
            .windows
            .iter()
            .any(|w| w.directories.values().any(|id| id == "spare"))
    );
    assert!(
        claim
            .windows
            .iter()
            .all(|w| !w.directories.contains_key("unshown"))
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let heirs = &claim.heirs["directory-only"];
    assert_eq!(heirs.len(), 1);
    let mut heir = claim.windows[heirs[0]].clone();
    heir.workspace.restoring = true;
    for tab in &mut heir.workspace.tabs {
        tab.holders += 1;
    }
    checkpoints.write("heir", &heir).unwrap();
    // A crash after writing the replacement, before retiring the old owner.
    let after_crash = checkpoints.plan_claim().unwrap();
    assert_eq!(
        after_crash
            .windows
            .iter()
            .flat_map(|w| w.directories.values())
            .filter(|id| *id == "spare")
            .count(),
        1
    );
    assert_eq!(after_crash.heirs["directory-only"].len(), 1);
    checkpoints
        .hand_over("directory-only", &["heir".into()])
        .unwrap();
    assert!(!path.exists());
}

#[test]
fn what_could_not_move_is_named() {
    let pair = Pair::filled();
    let store = pair.next.join("document-store");
    write(
        &store.join("signed-originals/board.json"),
        br#"{"version":7}"#,
    );
    write(&pair.next.join("diary.txt"), b"mine");
    write(&store.join("documents/book/later-format.bin"), b"unknown");
    assert!(pair.run().unwrap());
    assert_eq!(
        pair.records()[0]["left"],
        json!(["documents/book", "signed-originals/board.json", "diary.txt"])
    );
    // The document this version does not understand is there, only not opened.
    assert_eq!(pair.refused(), ["book"]);
    let unknown = pair.root.join("documents/book/later-format.bin");
    assert_eq!(fs::read(unknown).unwrap(), b"unknown");
    let diary = pair.asides()[0].join("diary.txt");
    assert_eq!(fs::read(diary).unwrap(), b"mine");
}

#[test]
fn only_the_fields_that_hold_a_path_a_fact_or_an_id_change() {
    let names = Names::from([
        (b"/a/b.pdf".to_vec(), b"/c/d.pdf".to_vec()),
        (b"file-v2:1:2:3:4".to_vec(), b"file-v2:5:6:7:8".to_vec()),
    ]);
    let record = br#"{ "destination":"/a/b.pdf", "/a/b.pdf" :1.50, "name":"/a/b.pdf",
        "q":"\"destination\":\"/a/b.pdf\"", "later":{"destination":"/a/b.pdf"},
        "current":{"witness":"file-v2:1:2:3:4 content-v2:9:aa"}, "baseline" : "file-v2:1:2:3:44",
        "unsettled":[{"temp":"x"},{"later":["/a/b.pdf"],"destination":"/a/b.pdf"}] "#;
    let expected = br#"{ "destination":"/c/d.pdf", "/a/b.pdf" :1.50, "name":"/a/b.pdf",
        "q":"\"destination\":\"/a/b.pdf\"", "later":{"destination":"/a/b.pdf"},
        "current":{"witness":"file-v2:5:6:7:8 content-v2:9:aa"}, "baseline" : "file-v2:1:2:3:44",
        "unsettled":[{"temp":"x"},{"later":["/a/b.pdf"],"destination":"/c/d.pdf"}] "#;
    assert_eq!(&*rewritten(record, &names, MANIFEST), expected);
    for torn in [
        &b"{\"destination\":\"/a/b.pdf"[..],
        b"]\"\\",
        b"\"/a/b.pdf\"",
        b"",
    ] {
        assert_eq!(&*rewritten(torn, &names, MANIFEST), torn);
    }
}

/// Next stopped during Save and this profile already uses the same document id.
#[test]
fn both_revisions_of_a_save_move_to_the_new_document_id() {
    let pair = Pair::new();
    let file = pair.base.join("shared.pdf");
    write(&file, b"%PDF-1.7 shared");
    working_copy(&pair.root, "book", &pair.base.join("other.pdf"));
    let from = pair.next.join("document-store");
    draft(&from, "book", &file);
    window(&from, "next", &[("book", &text(&file))]);
    let dir = from.join("documents/book");
    let mut first = json(&dir.join("drafts-abc.json"));
    first["metadata"]["openingPage"]["page"] = json!(2);
    let mut second = first.clone();
    second["annotationRecovery"]["workingByteRevision"] = json!("17");
    second["annotationRecovery"]["payload"]["annotationReadRevision"] = json!("17");
    second["annotationRecovery"]["payload"]["drafts"] = json!([{"text":"book"}]);
    let side = "drafts-meanwhile-1.json";
    let mut record = json!({"1":first,"17":second});
    fs::write(dir.join(side), record.to_string()).unwrap();

    assert!(pair.run().unwrap());
    let window = json(&pair.root.join("workspaces/next.json"));
    let id = window["tabs"]["tab-book"]["directory"].as_str().unwrap();
    assert_ne!(id, "book");
    let store = Store::open(&pair.root).unwrap();
    let document = DocumentDirectory::open(&store, id).unwrap();
    for revision in ["1", "17"] {
        record[revision]["annotationRecovery"]["documentInstanceId"] = json!(id);
    }
    assert_eq!(json(&document.path(side)), record);
    assert_eq!(document.drafts().unwrap().unwrap(), record["1"]);
}

/// A user can write anything into a note, also the path of the drawing it is on.
#[test]
fn text_of_the_user_that_looks_like_a_path_or_an_id_stays() {
    let pair = Pair::filled();
    let store = pair.next.join("document-store");
    // The id is taken here, so it changes, and the drawing gets another path.
    working_copy(&pair.root, "board", &pair.base.join("another.pdf"));
    let board = text(&pair.next.join("Whiteboards").join(BOARD));
    let file = store.join("documents/board/drafts-abc.json");
    let mut drafts = json(&file);
    let payload = &mut drafts["annotationRecovery"]["payload"];
    payload["entities"] = json!([{"contents": board, "documentInstanceId": "board"}]);
    payload["drafts"] = json!([{"text": board}, {"text": "board"}]);
    payload["metadata"] = json!({"bookmarks": {"items": [{"title": board}, {"title": "board"}]}});
    fs::write(&file, drafts.to_string()).unwrap();
    assert!(pair.run().unwrap());
    let id = fsio::list(&pair.root.join("documents"))
        .unwrap()
        .into_iter()
        .find(|id| !["board", "book", "own"].contains(&id.as_str()))
        .unwrap();
    assert_eq!(
        pair.manifest(&id).destination.as_deref(),
        Some(text(&pair.board()).as_str())
    );
    drafts["annotationRecovery"]["documentInstanceId"] = id.clone().into();
    let moved = pair.root.join("documents").join(id).join("drafts-abc.json");
    assert_eq!(json(&moved), drafts);
}

/// The renamed profile would hold the only copy of what both apps show.
#[cfg(unix)]
#[test]
fn folders_that_both_apps_share_through_a_link_are_not_moved() {
    use std::os::unix::fs::symlink;
    let boards = |profile: &Path| profile.join("Whiteboards");
    for here in [true, false] {
        let pair = Pair::filled();
        if here {
            symlink(boards(&pair.next), boards(&pair.profile)).unwrap();
        } else {
            fs::rename(boards(&pair.next), boards(&pair.profile)).unwrap();
            symlink(boards(&pair.profile), boards(&pair.next)).unwrap();
        }
        let before = files(&pair.next);
        let link = boards(if here { &pair.profile } else { &pair.next });
        for _ in 0..2 {
            let notice = pair.run_with(plenty).unwrap();
            assert_eq!(notice, Some(Notice::Shared(link.clone())), "{here}");
        }
        assert_eq!(files(&pair.next), before, "{here}");
        assert_eq!(fs::read(pair.board()).unwrap(), b"%PDF-1.7 drawn by hand");
        assert!(pair.asides().is_empty() && pair.records().is_empty());
        // Without the link everything moves.
        fs::remove_file(&link).unwrap();
        if !here {
            fs::rename(boards(&pair.profile), link).unwrap();
        }
        assert!(pair.run().unwrap());
        pair.assert_moved(&before);
    }
    let pair = Pair::filled();
    write(&pair.next.join("tessdata/my-own.traineddata"), b"mine");
    symlink(pair.next.join("tessdata"), pair.profile.join("tessdata")).unwrap();
    assert_eq!(
        pair.run_with(plenty).unwrap(),
        Some(Notice::Shared(pair.profile.join("tessdata")))
    );
    assert!(pair.next.exists());
}

/// The settings folder, or the folder of EVB Viewer in it, can be a link. The work of 0.1.637 is in
/// the store named after the path before the link, and Next is beside the link.
#[cfg(unix)]
#[test]
fn behind_a_link_the_work_of_both_apps_opens_from_one_store() {
    use std::os::unix::fs::symlink;
    for is_parent_linked in [true, false] {
        let mut pair = Pair::filled_at(fs::canonicalize(scratch("next")).unwrap());
        let spelled = if is_parent_linked {
            let linked = pair.base.join("linked");
            symlink(&pair.base, &linked).unwrap();
            let spelled = linked.join("EVB Viewer");
            let electron = resolve(&spelled, &pair.state).unwrap();
            fs::rename(pair.root.parent().unwrap(), electron.parent().unwrap()).unwrap();
            pair.root = electron;
            spelled
        } else {
            let spelled = pair.profile.clone();
            fs::create_dir(pair.base.join("disk")).unwrap();
            pair.profile = pair.base.join("disk/EVB Viewer");
            fs::rename(&spelled, &pair.profile).unwrap();
            symlink(&pair.profile, &spelled).unwrap();
            spelled
        };
        assert_eq!(beside(&spelled).unwrap(), pair.next);
        let before = files(&pair.next);
        let mut chosen =
            Chosen::find_in(&pair.profile, Some(spelled.clone()), &pair.state).unwrap();
        let mut exports = Exports::default();
        let free = plenty;
        let notice = run_in(&pair.next, &pair.profile, &mut chosen, free, &mut exports)
            .unwrap()
            .notice;
        assert!(matches!(notice, Some(Notice::Moved(_))), "{notice:?}");
        acknowledge(&pair.profile, &pair.asides());
        pair.assert_moved(&before);
        let build = ReleaseTag::parse_version("0.0.1-nightly.20261220.2").unwrap();
        let started = prepare_in(&pair.profile, chosen, &build, plenty)
            .map(|(_, finish)| finish())
            .unwrap();
        assert_eq!(started.root, pair.root);
        assert!(started.refused.is_empty(), "{:?}", started.refused);
        assert!(pair.root.join("documents/own/manifest.json").exists());
        assert!(super::left_out::untold(&pair.root).is_empty());
        let other = resolve(&pair.profile, &pair.state).unwrap();
        assert!(!other.parent().unwrap().exists());
        // The next start finds the same store.
        drop(started);
        let again = Chosen::find_in(&pair.profile, Some(spelled), &pair.state).unwrap();
        assert_eq!(again.root, pair.root);
    }
}

#[cfg(unix)]
#[test]
fn a_profile_that_is_a_link_is_named_until_it_is_a_folder() {
    use std::os::unix::fs::symlink;
    let pair = Pair::filled();
    let before = files(&pair.next);
    let real = pair.base.join("elsewhere");
    fs::rename(&pair.next, &real).unwrap();
    symlink(&real, &pair.next).unwrap();
    for _ in 0..2 {
        assert_eq!(
            pair.run_with(plenty).unwrap(),
            Some(Notice::Linked(pair.next.clone()))
        );
    }
    assert_eq!(files(&real), before);
    // A link to nothing, or to this app's own profile, holds no work of Next.
    for target in [&pair.base.join("nothing"), &pair.profile] {
        fs::remove_file(&pair.next).unwrap();
        symlink(target, &pair.next).unwrap();
        assert_eq!(pair.run_with(plenty).unwrap(), None);
    }
    fs::remove_file(&pair.next).unwrap();
    fs::rename(&real, &pair.next).unwrap();
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

/// The link stands for a bind mount or a network name, which no check of paths can see.
#[cfg(unix)]
#[test]
fn a_file_in_one_folder_under_two_paths_gets_a_copy_of_its_own() {
    let pair = Pair::new();
    let boards = pair.next.join("Whiteboards");
    write(&boards.join("once.pdf"), b"one name");
    write(&boards.join("sub/deep.pdf"), b"one name as well");
    std::os::unix::fs::symlink(&boards, pair.profile.join("Whiteboards")).unwrap();
    let mut left = Vec::new();
    let mut names = Names::new();
    let mut carried = carry_files(
        &pair.next,
        &pair.profile,
        &mut names,
        plenty,
        &mut left,
        &Earlier::default(),
        &mut Vec::new(),
    )
    .unwrap();
    carried.sort();
    let pairs = [
        ("once.pdf", "once (2).pdf"),
        ("sub/deep.pdf", "sub/deep (2).pdf"),
    ];
    assert_eq!(carried, pairs.map(|(a, b)| (a.to_owned(), b.to_owned())));
    assert!(left.is_empty());
    for (old, new) in pairs {
        let (old, new) = (boards.join(old), boards.join(new));
        assert!(!fsio::leads_to_one_file(&old, &new));
        assert_eq!(fs::read(old).unwrap(), fs::read(new).unwrap());
    }
}

#[test]
fn what_moved_is_told_until_the_reader_acknowledges_it() {
    for stage in ["next-committed", "next-placed", "next-finished"] {
        let pair = Pair::filled();
        write(&pair.next.join("diary.txt"), b"mine");
        kill_child_at(
            "store::installed::next_tests::next_child",
            CHILD_ENV,
            &pair.base,
            stage,
        );
        // The next start ends before its window opens as well.
        for _ in 0..2 {
            let notice = pair.run_with(plenty).unwrap();
            assert_eq!(notice, Some(Notice::Moved(pair.asides())), "{stage}");
        }
        acknowledge(&pair.profile, &pair.asides());
        assert_eq!(pair.run_with(plenty).unwrap(), None, "{stage}");
    }
    // Two moves, and no window until after the second.
    let pair = Pair::filled();
    for text in ["one", "two"] {
        write(&pair.next.join("diary.txt"), text.as_bytes());
        pair.run_with(plenty).unwrap();
    }
    let Some(Notice::Moved(mut folders)) = pair.run_with(plenty).unwrap() else {
        panic!("nothing told");
    };
    let mut asides = pair.asides();
    folders.sort();
    asides.sort();
    assert_eq!(asides.len(), 2);
    assert_eq!(folders, asides);
    acknowledge(&pair.profile, &folders[..1]);
    assert_eq!(
        pair.run_with(plenty).unwrap(),
        Some(Notice::Moved(folders[1..].to_vec()))
    );
}

#[test]
fn a_new_name_counts_on_from_the_old_number() {
    for (name, step, expected) in [
        ("a.pdf", 0, "a.pdf"),
        ("a.pdf", 1, "a (2).pdf"),
        ("a (2).pdf", 1, "a (3).pdf"),
        ("a (x).pdf", 2, "a (x) (3).pdf"),
        ("note", 1, "note (2)"),
        (".hidden", 1, ".hidden (2)"),
    ] {
        assert_eq!(numbered(name, step), expected);
    }
}
