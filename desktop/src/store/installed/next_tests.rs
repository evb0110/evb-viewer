use super::{inspection, next::*, resolve, space, tests::kill_child_at};
use crate::{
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
    workspace::recent::{self, ReadingView, Recent},
};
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
const DAY: u64 = 24 * 60 * 60;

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
        let pair = Self::at(scratch("next"));
        fs::create_dir(&pair.next).unwrap();
        fs::create_dir(&pair.profile).unwrap();
        pair
    }

    /// Unsaved working bytes, drafts on a whiteboard, a protected original, a window with both
    /// documents and choices. EVB Viewer has a document and a window of its own.
    fn filled() -> Self {
        let pair = Self::new();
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
        let notice = self.run_with(space::available)?;
        let moved = matches!(notice, Some(Notice::Moved(_)));
        if moved {
            acknowledge(&self.profile);
        }
        Ok(moved)
    }

    fn run_with(&self, free: fn(&Path) -> io::Result<u64>) -> io::Result<Option<Notice>> {
        run_in(&self.next, &self.profile, &self.state, free)
    }

    fn refused(&self) -> Vec<String> {
        inspection::inspect(&self.root)
            .unwrap()
            .refused
            .into_iter()
            .collect()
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
        assert_eq!(records[0]["left"], json!([]));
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
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

#[test]
fn a_disk_without_links_gets_copies_that_the_drafts_still_match() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    hooks::on("next-link", || Err(io::ErrorKind::Unsupported.into()));
    assert!(pair.run().unwrap());
    let kept = pair.asides()[0].join("Whiteboards").join(BOARD);
    assert!(!fsio::same_file(&kept, &pair.board()));
    pair.assert_moved(&before);
    let proven = witness::file_witness(&kept, true).unwrap().unwrap();
    assert_eq!(pair.records()[0]["files"][0]["witness"], proven);
}

#[test]
fn a_disk_that_fills_after_the_commit_shows_nothing_half_done() {
    for failing in 1..=4 {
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
    assert_eq!(
        pair.run_with(space::available).unwrap(),
        Some(Notice::Moved(vec![]))
    );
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
        there.remember(&file, place(page)).unwrap();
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
        json!({"version": 2, "usageCountEnabled": false, "agentMcpEnabled": true}),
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
    let models = json(&pair.profile.join("assistant/preferences.json"));
    assert_eq!(models["choices"]["one"]["model"], "ours");
    assert_eq!(models["choices"]["two"]["model"], "theirs");
    assert_eq!(models["favorites"]["one"], json!(["b", "c", "a"]));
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
    let notice = pair.run_with(space::available).unwrap();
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
    let later = SystemTime::now() + Duration::from_secs(400 * DAY);
    tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    assert_eq!(files(&aside), before);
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
        kept_notices::remember(&pair.next, &notice(&theirs, copy, cause)).unwrap();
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
        assert!(found.contains(&notice(&ours, copy, cause)), "{found:?}");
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
    hooks::on("next-files", || Err(io::ErrorKind::Interrupted.into()));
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
    assert_eq!(
        pair.run_with(space::available).unwrap(),
        Some(Notice::Later)
    );
    assert_eq!(files(&pair.next), before);
    assert!(pair.records().is_empty());
    drop(lock);
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

#[test]
fn a_store_that_cannot_open_takes_nothing_in() {
    let pair = Pair::filled();
    let before = files(&pair.next);
    let bad = pair.root.join("signed-originals/own.json");
    write(&bad, br#"{"version":7}"#);
    assert!(pair.run().is_err());
    assert_eq!(files(&pair.next), before);
    assert!(!pair.board().exists());
    fs::remove_file(bad).unwrap();
    pair.run().unwrap();
    pair.assert_moved(&before);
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

#[test]
fn the_renamed_profile_goes_after_thirty_days() {
    let pair = Pair::filled();
    assert!(pair.run().unwrap());
    let aside = pair.asides()[0].clone();
    let later = |days| SystemTime::now() + Duration::from_secs(days * DAY);
    tidy_at(&pair.next, &pair.profile, &pair.root, later(29), || {
        Ok(true)
    })
    .unwrap();
    assert!(aside.exists());
    // A clock that went back is no reason either.
    tidy_at(
        &pair.next,
        &pair.profile,
        &pair.root,
        SystemTime::UNIX_EPOCH,
        || Ok(true),
    )
    .unwrap();
    assert!(aside.exists());
    tidy_at(&pair.next, &pair.profile, &pair.root, later(31), || {
        Ok(true)
    })
    .unwrap();
    assert!(!aside.exists());
    assert_eq!(pair.records()[0]["cleared"], true);
    assert_eq!(fs::read(pair.board()).unwrap(), b"%PDF-1.7 drawn by hand");
    assert!(pair.refused().is_empty());
}

#[test]
fn the_next_app_goes_once_at_a_later_start() {
    let pair = Pair::filled();
    assert!(pair.run().unwrap());
    let removals = std::cell::Cell::new(0);
    let tidy = |minutes, answer: Result<bool, &str>| {
        let now = SystemTime::now() + Duration::from_secs(minutes * 60);
        tidy_at(&pair.next, &pair.profile, &pair.root, now, || {
            removals.set(removals.get() + 1);
            answer.map_err(io::Error::other)
        })
    };
    // Not while the start that moved the work still runs, and not while Next is in use again.
    tidy(0, Ok(true)).unwrap();
    fs::create_dir_all(&pair.next).unwrap();
    tidy(11, Ok(true)).unwrap();
    assert_eq!(removals.get(), 0);
    fs::remove_dir_all(&pair.next).unwrap();
    assert!(tidy(11, Err("a file is in use")).is_err());
    assert_eq!(pair.records()[0]["appRemoved"], false);
    // It runs, or its uninstaller has only just started: the app is still there.
    tidy(12, Ok(false)).unwrap();
    assert_eq!(pair.records()[0]["appRemoved"], false);
    tidy(13, Ok(true)).unwrap();
    assert_eq!(pair.records()[0]["appRemoved"], true);
    // A Next the user installs after that stays.
    tidy(14, Ok(true)).unwrap();
    assert_eq!(removals.get(), 3);
    assert_eq!(pair.asides().len(), 1);
}

#[test]
fn what_could_not_move_keeps_the_renamed_profile_for_good() {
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
        json!(["signed-originals/board.json", "documents/book", "diary.txt"])
    );
    // The document this version does not understand is there, only not opened.
    assert_eq!(pair.refused(), ["book"]);
    let unknown = pair.root.join("documents/book/later-format.bin");
    assert_eq!(fs::read(unknown).unwrap(), b"unknown");
    let aside = pair.asides()[0].clone();
    let later = SystemTime::now() + Duration::from_secs(400 * DAY);
    tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    assert_eq!(fs::read(aside.join("diary.txt")).unwrap(), b"mine");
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
            let notice = pair.run_with(space::available).unwrap();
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
        pair.run_with(space::available).unwrap(),
        Some(Notice::Shared(pair.profile.join("tessdata")))
    );
    assert!(pair.next.exists());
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
            pair.run_with(space::available).unwrap(),
            Some(Notice::Linked(pair.next.clone()))
        );
    }
    assert_eq!(files(&real), before);
    // A link to nothing, or to this app's own profile, holds no work of Next.
    for target in [&pair.base.join("nothing"), &pair.profile] {
        fs::remove_file(&pair.next).unwrap();
        symlink(target, &pair.next).unwrap();
        assert_eq!(pair.run_with(space::available).unwrap(), None);
    }
    fs::remove_file(&pair.next).unwrap();
    fs::rename(&real, &pair.next).unwrap();
    assert!(pair.run().unwrap());
    pair.assert_moved(&before);
}

/// The link stands for a bind mount or a network name, which no check of paths can see.
#[cfg(unix)]
#[test]
fn a_file_in_one_folder_under_two_paths_is_not_carried() {
    let pair = Pair::new();
    let boards = pair.next.join("Whiteboards");
    write(&boards.join("once.pdf"), b"one name");
    write(&boards.join("sub/deep.pdf"), b"one name as well");
    write(&boards.join("twice.pdf"), b"two names");
    fs::hard_link(boards.join("twice.pdf"), pair.base.join("second.pdf")).unwrap();
    std::os::unix::fs::symlink(&boards, pair.profile.join("Whiteboards")).unwrap();
    let mut left = Vec::new();
    let mut names = Names::new();
    let carried = carry_files(
        &pair.next,
        &pair.profile,
        &mut names,
        space::available,
        &mut left,
    )
    .unwrap();
    assert_eq!(carried.len(), 3);
    left.sort();
    assert_eq!(left, ["Whiteboards/once.pdf", "Whiteboards/sub/deep.pdf"]);
    // The folder itself is shared, so even the file with a second name must not go.
    fs::remove_file(boards.join("once.pdf")).unwrap();
    fs::remove_dir_all(boards.join("sub")).unwrap();
    assert!(
        only_here(&pair.next, &pair.profile, &pair.root, &carried)
            .unwrap()
            .is_some()
    );
}

#[cfg(unix)]
#[test]
fn a_renamed_profile_that_a_link_here_leads_into_is_not_deleted() {
    let pair = Pair::filled();
    assert!(pair.run().unwrap());
    let aside = pair.asides()[0].clone();
    let link = pair.profile.join("tessdata");
    std::os::unix::fs::symlink(aside.join("Whiteboards"), &link).unwrap();
    let later = SystemTime::now() + Duration::from_secs(400 * DAY);
    tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    assert!(aside.join("Whiteboards").join(BOARD).exists());
    fs::remove_file(link).unwrap();
    tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    assert!(!aside.exists());
}

/// As a record that never proved anything.
fn forget_witnesses(pair: &Pair) {
    let mut record = pair.records().remove(0);
    for file in record["files"].as_array_mut().unwrap() {
        file.as_object_mut().unwrap().remove("witness").unwrap();
    }
    let name = format!("next-{}.json", record["id"].as_str().unwrap());
    let path = pair.profile.join("native-migration").join(name);
    fs::write(path, record.to_string()).unwrap();
}

#[test]
fn the_renamed_profile_goes_only_when_every_whiteboard_is_there_twice() {
    // What happens to `sub/deep.pdf` in the renamed profile or here, and whether that one goes.
    type Change = fn(&Pair, &Path, &Path);
    fn replace(path: &Path, bytes: &[u8]) {
        fs::remove_file(path).unwrap();
        fs::write(path, bytes).unwrap();
    }
    let changes: &[(&str, bool, Change)] = &[
        ("hard link", true, |_, _, _| {}),
        ("copy", true, |_, _, ours| replace(ours, b"deep")),
        ("edited", true, |_, _, ours| replace(ours, b"drawn on")),
        ("deleted", true, |_, _, ours| fs::remove_file(ours).unwrap()),
        ("old file changed", false, |_, theirs, _| {
            replace(theirs, b"DEEP");
        }),
        (
            "old file changed, new one deleted",
            false,
            |_, theirs, ours| {
                replace(theirs, b"DEEP");
                fs::remove_file(ours).unwrap();
            },
        ),
        ("edited without a record", false, |pair, _, ours| {
            replace(ours, b"drawn on");
            forget_witnesses(pair);
        }),
        ("deleted without a record", false, |pair, _, ours| {
            fs::remove_file(ours).unwrap();
            forget_witnesses(pair);
        }),
        ("copy without a record", true, |pair, _, ours| {
            replace(ours, b"deep");
            forget_witnesses(pair);
        }),
        ("added later", false, |_, theirs, _| {
            fs::write(theirs.with_file_name("new.pdf"), b"new").unwrap();
        }),
        #[cfg(unix)]
        ("one folder under two paths", false, |_, theirs, ours| {
            let (theirs, ours) = (theirs.parent().unwrap(), ours.parent().unwrap());
            fs::remove_dir_all(ours).unwrap();
            std::os::unix::fs::symlink(theirs, ours).unwrap();
        }),
        #[cfg(unix)]
        ("edited, and a deep link", false, |pair, theirs, ours| {
            replace(ours, b"drawn on");
            let link = pair.profile.join("notes/old");
            fs::create_dir(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(theirs.parent().unwrap(), link).unwrap();
        }),
    ];
    for (name, goes, change) in changes {
        let pair = Pair::filled();
        let deep = Path::new("Whiteboards/sub/deep.pdf");
        write(&pair.next.join(deep), b"deep");
        assert!(pair.run().unwrap());
        let aside = pair.asides()[0].clone();
        change(&pair, &aside.join(deep), &pair.profile.join(deep));
        let before = files(&aside);
        let later = SystemTime::now() + Duration::from_secs(400 * DAY);
        tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
        assert_eq!(aside.exists(), !goes, "{name}");
        assert_eq!(pair.records()[0]["cleared"], *goes, "{name}");
        if !goes {
            assert_eq!(files(&aside), before, "{name}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_renamed_profile_that_cannot_be_read_stays() {
    use std::os::unix::fs::PermissionsExt;
    let pair = Pair::filled();
    write(&pair.next.join("preview-cache/page.png"), b"cached");
    assert!(pair.run().unwrap());
    let aside = pair.asides()[0].clone();
    let closed = aside.join("preview-cache");
    let mode = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    // An administrator reads it all the same.
    let unreadable = fs::read_dir(&closed).is_err();
    let later = SystemTime::now() + Duration::from_secs(400 * DAY);
    tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    if unreadable {
        assert!(aside.join("Whiteboards").join(BOARD).exists());
        mode(0o700);
        tidy_at(&pair.next, &pair.profile, &pair.root, later, || Ok(true)).unwrap();
    }
    assert!(!aside.exists());
}

#[test]
fn what_moved_is_told_until_a_window_showed_it() {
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
            let notice = pair.run_with(space::available).unwrap();
            assert_eq!(notice, Some(Notice::Moved(pair.asides())), "{stage}");
        }
        acknowledge(&pair.profile);
        assert_eq!(pair.run_with(space::available).unwrap(), None, "{stage}");
    }
    // Two moves, and no window until after the second.
    let pair = Pair::filled();
    for text in ["one", "two"] {
        write(&pair.next.join("diary.txt"), text.as_bytes());
        pair.run_with(space::available).unwrap();
    }
    let Some(Notice::Moved(mut folders)) = pair.run_with(space::available).unwrap() else {
        panic!("nothing told");
    };
    let mut asides = pair.asides();
    folders.sort();
    asides.sort();
    assert_eq!(asides.len(), 2);
    assert_eq!(folders, asides);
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
