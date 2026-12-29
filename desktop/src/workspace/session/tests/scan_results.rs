//! Scan cleanup results 0.1.637 had opened and nobody had saved. The records are those its own store and
//! checkpoint code writes (`desktop/scripts/old-reader`), with only the paths and ids put in.
use super::*;
use crate::{
    scan::completed::{bring_in_from, testing},
    store::{directory::DocumentDirectory, drill::testing as hooks, fsio, witness},
};

const UUID: &str = "0b7c2d1e-1111-4222-8333-444455556666";
const DIRECTORY: &str = "0add493d-7973-4674-a1be-c98a6be21be4";
const TAB: &str = "tab-0b7c2d1e-1111-4222-8333-444455556666";
const NAME: &str = "Book-clean.pdf";

/// What the old app leaves of a result: opened, with unsaved drafts, with changed bytes, with a private copy
/// and no change, and after a normal quit, which removes its copies.
const CASES: [&str; 5] = ["open", "drafts", "edit", "clean", "quit"];

struct Old {
    _base: tempfile::TempDir,
    profile: PathBuf,
    temp: PathBuf,
    checkpoints: Checkpoints,
    file: PathBuf,
    /// The bytes the reader saw.
    bytes: Vec<u8>,
}

fn old(case: &str, in_temp: bool) -> Old {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let (profile, temp) = (root.join("profile"), root.join("tmp/evb-viewer"));
    let store = Store::open(&root.join("store")).unwrap();
    let mut bytes = crate::whiteboard::build_blank_pdf(2);
    let place = if in_temp { &temp } else { &profile };
    let entry = testing::finished(place, UUID, NAME, &bytes);
    let file = PathBuf::from(entry["outputPdfPath"].as_str().unwrap());
    let directory = store.root().join("documents").join(DIRECTORY);
    let working = directory.join("document.pdf");
    if case != "quit" {
        std::fs::create_dir_all(&directory).unwrap();
        let fact = witness::path_fact(&file).unwrap().unwrap();
        let mut manifest = json!({
            "version": 1, "ext": "pdf", "next": 2, "history": [], "destination": file,
            "baseline": fact, "destinationTextIdentity": "ti1:6944d6b6940b4451995aca16508accdb",
        });
        if case == "drafts" {
            let drafts = "drafts-c21c03f1-4eb5-48fa-8c04-a72611cbac4e.json";
            manifest["drafts"] = json!(drafts);
            let record = json!({"annotationRecovery": {
                "artifactId": "document-drafts", "documentInstanceId": "session",
                "workingCopyRef": working, "workingByteRevision": "1",
                "annotationMutationGeneration": 0,
                "payload": {
                    "version": 3, "annotationReadRevision": null, "annotationMutationGeneration": 0,
                    "changedFields": {}, "entities": [], "drafts": [],
                    "metadata": {"openingPage": {"revision": 1, "dirty": true, "page": 1}},
                },
            }});
            std::fs::write(directory.join(drafts), record.to_string()).unwrap();
        }
        if case == "edit" {
            bytes = crate::whiteboard::build_blank_pdf(3);
            std::fs::write(directory.join("r2.pdf"), &bytes).unwrap();
            manifest["next"] = json!(3);
            manifest["history"] = json!([{"id": 1, "witness": fact,
                "textIdentity": "ti1:6944d6b6940b4451995aca16508accdb"}]);
            manifest["current"] = json!({"id": 2, "file": "r2.pdf", "length": bytes.len(),
                "textIdentity": "ti1:48792fb686da44c992f17520fcc2cc33"});
        }
        if case == "clean" {
            std::fs::write(directory.join("r1.pdf"), &bytes).unwrap();
            manifest["current"] = json!({"id": 1, "file": "r1.pdf", "length": bytes.len(),
                "witness": fact, "textIdentity": "ti1:6944d6b6940b4451995aca16508accdb"});
        }
        std::fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    }
    let pane = "pane-0b7c2d1e-1111-4222-8333-444455556666";
    let checkpoint = json!({
        "version": 1, "tabs": {TAB: {"directory": DIRECTORY, "view": null}},
        "layout": {"checkpoint": {
            "version": 1, "capturedAt": 1766000000000_i64, "activePaneId": pane, "activeTabId": TAB,
            "layout": {"type": "leaf", "paneId": pane},
            "panes": [{"paneId": pane, "tabIds": [TAB], "activeTabId": TAB}],
            "tabs": [{
                "tabId": TAB, "paneId": pane, "fileName": NAME, "sourceRef": file,
                "workingCopyRef": working, "requiresSaveAsOnFirstSave": true, "isDjvu": false,
                "currentPage": 1, "zoom": 1, "zoomMode": "fit-width",
            }],
        }},
    });
    let old = Old {
        _base: base,
        profile,
        temp,
        checkpoints: Checkpoints::new(store),
        file,
        bytes,
    };
    old.write(
        "7aa853d6-14d7-4b9a-a158-b426608d0bca",
        &checkpoint.to_string(),
    );
    old
}

impl Old {
    fn checkpoint(&self, window: &str) -> PathBuf {
        let folder = self.checkpoints.store.root().join("workspaces");
        std::fs::create_dir_all(&folder).unwrap();
        folder.join(format!("{window}.json"))
    }

    fn write(&self, window: &str, text: &str) {
        std::fs::write(self.checkpoint(window), text).unwrap();
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.checkpoint("7aa853d6-14d7-4b9a-a158-b426608d0bca")).unwrap()
    }

    fn start(&self) -> Restore {
        let brought = bring_in_from(&self.profile, &self.temp, &self.checkpoints);
        assert!(brought.kept.is_empty());
        claim_with(&self.checkpoints, &brought.waiting).unwrap()
    }

    /// A start on a full disk. The claim itself still runs: it writes nothing it needs.
    fn start_without_space(&self) -> Restore {
        hooks::on("commit", || Err(std::io::Error::other("the disk is full")));
        let restore = self.start();
        hooks::clear();
        restore
    }

    fn list_as_not_reopened(&self) {
        let mut checkpoint: serde_json::Value = serde_json::from_str(&self.text()).unwrap();
        checkpoint["tabs"] = json!({});
        let layout = &mut checkpoint["layout"]["checkpoint"];
        layout["tabs"] = json!([]);
        layout["panes"][0]["tabIds"] = json!([]);
        layout["panes"][0]["activeTabId"] = json!(null);
        layout["activeTabId"] = json!(null);
        layout["notReopened"] = json!([{"fileName": NAME, "sourceRef": self.file}]);
        self.write(
            "7aa853d6-14d7-4b9a-a158-b426608d0bca",
            &checkpoint.to_string(),
        );
    }

    fn documents(&self) -> usize {
        fsio::list(&self.checkpoints.store.root().join("documents"))
            .unwrap()
            .len()
    }

    /// One unsaved document with the reader's bytes, in `tabs` tabs, which only Save As can write.
    fn assert_unsaved(&self, restore: &Restore, tabs: usize, case: &str) {
        let shown: Vec<_> = restore
            .claim
            .windows
            .iter()
            .flat_map(|window| &window.workspace.tabs)
            .collect();
        assert_eq!(shown.len(), tabs, "{case}");
        for tab in shown {
            assert_eq!(tab.requires_save_as_on_first_save, Some(true), "{case}");
            assert_eq!(tab.source_ref, None, "{case}");
            assert_eq!(tab.file_name.as_deref(), Some(NAME), "{case}");
        }
        assert_eq!(
            (self.documents(), restore.recovered.len()),
            (1, 1),
            "{case}"
        );
        let recovered = restore.recovered.values().next().unwrap().as_ref();
        let recovered = recovered.unwrap_or_else(|_| panic!("{case}: the result must reopen"));
        assert!(recovered.edits.needs_save_as(), "{case}");
        let working = recovered.edits.working().unwrap();
        assert_eq!(std::fs::read(&working.path).unwrap(), self.bytes, "{case}");
    }
}

#[test]
fn a_scan_cleanup_result_the_old_app_had_open_stays_unsaved() {
    for case in CASES {
        for in_temp in [false, true] {
            let old = old(case, in_temp);
            // A start that ends before the first new checkpoint finds the same again.
            for _ in 0..2 {
                old.assert_unsaved(&old.start(), 1, case);
            }
            // The old app may delete its file any day; it is not needed any more.
            std::fs::remove_file(&old.file).unwrap();
            let restore = old.start();
            old.assert_unsaved(&restore, 1, case);
            assert!(restore.claim.windows[0].directories.contains_key(TAB));
            if case == "drafts" {
                let (_, recovered) = restore.recovered.into_iter().next().unwrap();
                assert!(recovered.ok().unwrap().edits.dirty());
                let id = DIRECTORY;
                let kept = DocumentDirectory::open(&old.checkpoints.store, id).unwrap();
                assert!(kept.drafts().unwrap().is_some());
            }
        }
    }
}

#[test]
fn a_start_that_failed_while_taking_a_result_over_loses_and_doubles_nothing() {
    for case in CASES {
        for failing in 1..=5 {
            let old = old(case, false);
            let mut reached = 0;
            hooks::on("commit", move || {
                reached += 1;
                if reached == failing {
                    return Err(std::io::Error::other("the disk is full"));
                }
                Ok(())
            });
            bring_in_from(&old.profile, &old.temp, &old.checkpoints);
            hooks::clear();
            old.assert_unsaved(&old.start(), 1, &format!("{case} {failing}"));
        }
    }
}

/// A partial restore of the profile brings records back without the bytes they name. The records alone do
/// not count: the document is made again of the old file, and the old app's record of it stays until then.
#[test]
fn a_document_that_lost_its_bytes_is_made_again_of_the_old_file() {
    let made = format!("scan-cleanup-{UUID}");
    for case in ["quit", "open", "edit"] {
        for damage in ["missing", "short", "other bytes"] {
            if (case, damage) == ("edit", "other bytes") {
                // 0.1.637 notes nothing that tells an edited copy's bytes from others of that length.
                continue;
            }
            let name = format!("{case}, {damage}");
            let old = old(case, false);
            let original = std::fs::read(&old.file).unwrap();
            if case != "edit" {
                old.start();
            }
            let broken = if case == "quit" {
                made.as_str()
            } else {
                DIRECTORY
            };
            let folder = old.checkpoints.store.root().join("documents");
            let manifest = std::fs::read(folder.join(broken).join("manifest.json")).unwrap();
            let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
            let revision = folder
                .join(broken)
                .join(manifest["current"]["file"].as_str().unwrap());
            let mut bytes = std::fs::read(&revision).unwrap();
            match damage {
                "missing" => std::fs::remove_file(&revision).unwrap(),
                "short" => std::fs::write(&revision, &bytes[..bytes.len() / 2]).unwrap(),
                _ => {
                    bytes[20] ^= 1;
                    std::fs::write(&revision, &bytes).unwrap();
                }
            }
            let entry = json!({"version": 1, "outputPdfPath": old.file, "completedAtMs": 1});
            let entries = json!([entry]).to_string();
            std::fs::write(testing::journal(&old.profile), &entries).unwrap();

            // While it cannot be made again, the old app's record stays.
            hooks::on("commit", || Err(std::io::Error::other("the disk is full")));
            bring_in_from(&old.profile, &old.temp, &old.checkpoints);
            hooks::clear();
            assert_eq!(
                std::fs::read_to_string(testing::journal(&old.profile)).unwrap(),
                entries,
                "{name}"
            );

            let mut shown = None;
            for start in 1..=3 {
                let name = format!("{name}, start {start}");
                let restore = old.start();
                assert!(!testing::journal(&old.profile).exists(), "{name}");
                let id = restore.claim.windows[0].directories[TAB].clone();
                assert_ne!(id, broken, "{name}");
                assert_eq!(*shown.get_or_insert(id.clone()), id, "{name}");
                let Some(Ok(recovered)) = restore.recovered.get(&id) else {
                    panic!("{name}: the result must reopen");
                };
                assert!(recovered.edits.needs_save_as(), "{name}");
                let working = recovered.edits.working().unwrap();
                assert_eq!(std::fs::read(&working.path).unwrap(), original, "{name}");
                assert!(folder.join(broken).join("manifest.json").exists(), "{name}");
                if start == 2 {
                    std::fs::remove_file(&old.file).unwrap();
                }
            }
        }
    }
}

/// The one document of `restore` waits for its copy: unsaved, with the reader's bytes, and named by its tab
/// as the old app names it, so the next start tries again.
fn assert_waits(old: &Old, restore: &Restore, tabs: usize, case: &str) {
    let shown: Vec<_> = restore
        .claim
        .windows
        .iter()
        .flat_map(|window| &window.workspace.tabs)
        .collect();
    assert_eq!(shown.len(), tabs, "{case}");
    for tab in shown {
        assert_eq!(tab.requires_save_as_on_first_save, Some(true), "{case}");
        assert_eq!(tab.source_ref.as_deref(), old.file.to_str(), "{case}");
        assert_eq!(tab.file_name.as_deref(), Some(NAME), "{case}");
    }
    assert_eq!(restore.recovered.len(), 1, "{case}");
    let recovered = restore.recovered.values().next().unwrap().as_ref();
    let recovered = recovered.unwrap_or_else(|_| panic!("{case}: the result must reopen"));
    assert!(recovered.edits.dirty(), "{case}: a close must ask");
    assert!(recovered.edits.needs_save_as(), "{case}");
    let working = recovered.edits.working();
    let path = working.map_or(recovered.source.clone(), |lease| lease.path.clone());
    assert_eq!(std::fs::read(path).unwrap(), old.bytes, "{case}");
}

/// On a full disk nothing can be copied. The result stays unsaved in every start until there is space.
#[test]
fn a_result_that_cannot_be_copied_stays_unsaved_until_it_is() {
    for case in CASES {
        for in_temp in [false, true] {
            let old = old(case, in_temp);
            for _ in 0..2 {
                let mut restore = old.start_without_space();
                assert_waits(&old, &restore, 1, case);
                // The window writes what it shows, and the claimed checkpoint goes.
                let mut stored = restore.claim.windows.remove(0);
                stored.workspace.restoring = true;
                old.checkpoints
                    .write("7aa853d6-14d7-4b9a-a158-b426608d0bca", &stored)
                    .unwrap();
            }
            for _ in 0..2 {
                old.assert_unsaved(&old.start(), 1, case);
            }
        }
    }
}

/// The old app deletes its file while the store has the only other copy and cannot take it over yet.
#[test]
fn the_only_copy_of_a_result_stays_while_it_cannot_be_taken_over() {
    for shown in [true, false] {
        let old = old("clean", false);
        std::fs::remove_file(&old.file).unwrap();
        if !shown {
            std::fs::remove_file(old.checkpoint("7aa853d6-14d7-4b9a-a158-b426608d0bca")).unwrap();
        }
        for _ in 0..2 {
            assert_waits(&old, &old.start_without_space(), 1, &format!("{shown}"));
        }
        let restore = old.start_without_space();
        let recovered = restore.recovered.into_values().next().unwrap();
        let edits = recovered.ok().unwrap().edits;
        let projection = edits.projection();
        assert!(projection.requires_save_as && projection.working.is_some());
        drop(edits);
        old.assert_unsaved(&old.start(), 1, &format!("{shown}"));
    }
}

/// The old app's folder is reached through a link, by its records or by this app, and its results are gone,
/// alone or with the whole folder. The store has the only copy, which is still a result nobody saved.
#[cfg(unix)]
#[test]
fn the_only_copy_of_a_result_behind_a_link_stays_unsaved() {
    for case in ["clean", "edit"] {
        for (in_temp, records_name_the_link) in
            [(false, true), (false, false), (true, true), (true, false)]
        {
            for whole_folder in [false, true] {
                let name = format!("{case} {in_temp} {records_name_the_link} {whole_folder}");
                let mut old = old(case, in_temp);
                let place = if in_temp {
                    &mut old.temp
                } else {
                    &mut old.profile
                };
                let real = place.clone();
                let link = real.with_file_name("linked");
                std::os::unix::fs::symlink(&real, &link).unwrap();
                if !records_name_the_link {
                    *place = link.clone();
                }
                let documents = old.checkpoints.store.root().join("documents");
                for record in [
                    old.checkpoint("7aa853d6-14d7-4b9a-a158-b426608d0bca"),
                    documents.join(DIRECTORY).join("manifest.json"),
                ] {
                    let text = std::fs::read_to_string(&record).unwrap();
                    let through_link = text.replace(
                        &format!("{}/", real.display()),
                        &format!("{}/", link.display()),
                    );
                    assert_ne!(through_link, text);
                    if records_name_the_link {
                        std::fs::write(&record, through_link).unwrap();
                    }
                }
                let gone = if whole_folder {
                    real.join("scan-cleanup")
                } else {
                    old.file.parent().unwrap().to_owned()
                };
                std::fs::remove_dir_all(gone).unwrap();
                for _ in 0..2 {
                    old.assert_unsaved(&old.start(), 1, &name);
                }
            }
        }
    }
}

/// The disk is full after the note and the first commit of the takeover, and then the old app deletes its file.
#[test]
fn a_takeover_is_one_commit() {
    let old = old("open", false);
    let mut reached = 0;
    hooks::on("commit", move || {
        reached += 1;
        if reached <= 2 {
            return Ok(());
        }
        Err(std::io::Error::other("the disk is full"))
    });
    old.start();
    hooks::clear();
    std::fs::remove_file(&old.file).unwrap();
    for _ in 0..2 {
        old.assert_unsaved(&old.start_without_space(), 1, "one commit");
    }
}

/// The process stops between the copy and its commit: what the store holds at that moment, without any of
/// the cleanup a returned error runs.
fn stopped_after_the_copy(case: &str, shown: bool) -> (Old, PathBuf) {
    let old = old(case, false);
    if !shown {
        // Only the journal names it, or nothing but the copy.
        let entry = json!({"version": 1, "outputPdfPath": old.file, "completedAtMs": 1});
        std::fs::write(testing::journal(&old.profile), json!([entry]).to_string()).unwrap();
        std::fs::remove_file(old.checkpoint("7aa853d6-14d7-4b9a-a158-b426608d0bca")).unwrap();
    }
    let documents = old.checkpoints.store.root().join("documents");
    let stopped = documents.with_file_name("stopped");
    let id = if case == "quit" {
        format!("scan-cleanup-{UUID}")
    } else {
        DIRECTORY.to_owned()
    };
    let (from, to) = (documents.join(&id), stopped.join(&id));
    hooks::on("commit", move || {
        if !to.exists() && from.join("r1.pdf").exists() {
            std::fs::create_dir_all(&to).unwrap();
            for name in fsio::list(&from).unwrap() {
                std::fs::copy(from.join(&name), to.join(&name)).unwrap();
            }
        }
        if to.exists() {
            return Err(std::io::Error::other("the process has stopped"));
        }
        Ok(())
    });
    bring_in_from(&old.profile, &old.temp, &old.checkpoints);
    hooks::clear();
    std::fs::remove_dir_all(&documents).unwrap();
    std::fs::rename(&stopped, &documents).unwrap();
    let copy = documents.join(id).join("r1.pdf");
    assert_eq!(std::fs::read(&copy).unwrap(), old.bytes, "{case}");
    (old, copy)
}

/// A restart empties the folder for temporary files, so the copy is all there is.
#[test]
fn a_copy_a_stopped_start_did_not_commit_comes_back_without_the_old_file() {
    for case in ["open", "drafts", "quit"] {
        for shown in [true, false] {
            let name = format!("{case} {shown}");
            let (old, copy) = stopped_after_the_copy(case, shown);
            std::fs::remove_file(&old.file).unwrap();
            // A start that cannot write keeps it.
            old.start_without_space();
            assert_eq!(std::fs::read(&copy).unwrap(), old.bytes, "{name}");
            for _ in 0..2 {
                let restore = old.start();
                old.assert_unsaved(&restore, 1, &name);
                if case == "drafts" {
                    let recovered = restore.recovered.into_values().next().unwrap();
                    assert!(recovered.ok().unwrap().edits.dirty(), "{name}");
                }
            }
        }
    }
}

/// The old app keeps a path as it was opened, also through a linked folder. The store takes the real path at
/// the next open, and the copy must stay known under it.
#[cfg(unix)]
#[test]
fn a_copy_of_a_result_behind_a_linked_folder_stays_known_under_the_real_path() {
    let (old, copy) = stopped_after_the_copy("open", true);
    let link = old.profile.with_file_name("linked");
    std::os::unix::fs::symlink(&old.profile, &link).unwrap();
    let manifest = copy.with_file_name("manifest.json");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let real = format!("{}/", old.profile.display());
    let through_link = text.replace(&real, &format!("{}/", link.display()));
    assert_ne!(through_link, text);
    std::fs::write(&manifest, through_link).unwrap();

    let mut document = DocumentDirectory::open(&old.checkpoints.store, DIRECTORY).unwrap();
    assert_eq!(
        document.snapshot().destination.as_deref(),
        old.file.to_str()
    );
    // Any commit writes the real path.
    document.set_drafts(None, None, Default::default()).unwrap();
    drop(document);
    std::fs::remove_file(&old.file).unwrap();
    for _ in 0..2 {
        old.assert_unsaved(&old.start(), 1, "linked");
    }
}

/// The old file goes right after the copy, or the store's folder cannot be flushed. The copy is whole, so it
/// stays, and the document needs the old file no more.
#[test]
fn a_whole_copy_stays_when_the_start_goes_wrong_right_after_it() {
    for case in ["open", "drafts", "quit"] {
        for gone in [true, false] {
            let name = format!("{case} {gone}");
            let old = old(case, false);
            let file = old.file.clone();
            hooks::on("revision-directory-sync", move || {
                if gone {
                    let _ = std::fs::remove_file(&file);
                    return Ok(());
                }
                Err(std::io::Error::other("the folder cannot be flushed"))
            });
            bring_in_from(&old.profile, &old.temp, &old.checkpoints);
            hooks::clear();
            if !gone {
                std::fs::remove_file(&old.file).unwrap();
            }
            for _ in 0..2 {
                old.assert_unsaved(&old.start(), 1, &name);
            }
        }
    }
}

/// A copy that cannot be read for a moment is not one with other bytes: nothing replaces it, whether the old
/// file is there or not, and the next start finishes it.
#[test]
fn a_copy_that_cannot_be_read_now_stays_for_the_next_start() {
    for case in ["open", "drafts", "quit"] {
        for gone in [true, false] {
            let name = format!("{case} {gone}");
            let (old, copy) = stopped_after_the_copy(case, true);
            if gone {
                std::fs::remove_file(&old.file).unwrap();
            }
            let before = witness::path_fact(&copy).unwrap();
            hooks::on("taken-copy-read", || {
                Err(std::io::Error::other("the copy cannot be read now"))
            });
            old.start();
            hooks::clear();
            assert_eq!(witness::path_fact(&copy).unwrap(), before, "{name}");
            if !gone {
                std::fs::remove_file(&old.file).unwrap();
            }
            for _ in 0..2 {
                old.assert_unsaved(&old.start(), 1, &name);
            }
        }
    }
}

/// Another program writes the old file between the note and the copy, and then the file goes. Nobody knows
/// whose bytes the copy has: it stays and is never shown.
#[test]
fn a_copy_of_a_file_that_changed_meanwhile_stays_and_is_not_shown() {
    for case in ["open", "quit"] {
        let old = old(case, false);
        let other = crate::whiteboard::build_blank_pdf(7);
        let (file, bytes) = (old.file.clone(), other.clone());
        // The document of a result without one is made first.
        let mut before_note = usize::from(case == "quit");
        hooks::on("commit", move || {
            if before_note == 0 && file.exists() {
                std::fs::write(&file, &bytes).unwrap();
            }
            before_note = before_note.saturating_sub(1);
            Ok(())
        });
        let file = old.file.clone();
        hooks::on("revision-directory-sync", move || {
            let _ = std::fs::remove_file(&file);
            Ok(())
        });
        bring_in_from(&old.profile, &old.temp, &old.checkpoints);
        hooks::clear();
        assert!(!old.file.exists(), "{case}");
        let documents = old.checkpoints.store.root().join("documents");
        let id = fsio::list(&documents).unwrap().remove(0);
        for _ in 0..2 {
            let restore = old.start();
            for recovered in restore.recovered.into_values().flatten() {
                assert!(recovered.edits.working().is_none(), "{case}");
            }
            let copy = std::fs::read(documents.join(&id).join("r1.pdf")).unwrap();
            assert_eq!(copy, other, "{case}");
        }
    }
}

/// Bytes that are not those the note names are never shown as the result. They stay while nothing else
/// holds it, and the old file replaces them.
#[test]
fn half_a_copy_is_not_shown_and_not_deleted() {
    for case in ["open", "quit"] {
        let (old, copy) = stopped_after_the_copy(case, true);
        let half = &old.bytes[..old.bytes.len() / 2];
        std::fs::write(&copy, half).unwrap();
        let away = old.profile.join("away.pdf");
        std::fs::rename(&old.file, &away).unwrap();
        for _ in 0..2 {
            let restore = old.start();
            for recovered in restore.recovered.into_values().flatten() {
                assert!(recovered.edits.working().is_none(), "{case}");
            }
            assert_eq!(std::fs::read(&copy).unwrap(), half, "{case}");
        }
        std::fs::rename(&away, &old.file).unwrap();
        old.start();
        assert_eq!(std::fs::read(&copy).unwrap(), old.bytes, "{case}");
        std::fs::remove_file(&old.file).unwrap();
        old.assert_unsaved(&old.start(), 1, case);
    }
}

#[test]
fn two_views_and_the_list_of_files_not_reopened_wait_for_one_copy() {
    for case in ["open", "drafts", "quit"] {
        let old = old(case, false);
        old.write(
            "8aa853d6-14d7-4b9a-a158-b426608d0bca",
            &old.text()
                .replace(DIRECTORY, "1add493d-7973-4674-a1be-c98a6be21be4")
                .replace("tab-0b7c", "tab-1b7c")
                .replace("pane-0b7c", "pane-1b7c"),
        );
        assert_waits(&old, &old.start_without_space(), 2, case);
        old.assert_unsaved(&old.start(), 2, case);
    }
    let old = old("quit", false);
    old.list_as_not_reopened();
    let restore = old.start_without_space();
    assert_waits(&old, &restore, 1, "not reopened");
    let workspace = &restore.claim.windows[0].workspace;
    assert!(workspace.not_reopened.is_none());
    assert_eq!(
        workspace.panes[0].tab_ids,
        [workspace.tabs[0].tab_id.clone()]
    );
    old.assert_unsaved(&old.start(), 1, "not reopened");
}

/// The store has room and the checkpoint cannot be written: this start shows what the store holds, once.
#[cfg(unix)]
#[test]
fn a_result_is_shown_once_while_its_checkpoint_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    for case in ["quit", "drafts"] {
        let old = old(case, false);
        let second = old.checkpoint("8aa853d6-14d7-4b9a-a158-b426608d0bca");
        old.write(
            "8aa853d6-14d7-4b9a-a158-b426608d0bca",
            &old.text()
                .replace(DIRECTORY, "1add493d-7973-4674-a1be-c98a6be21be4")
                .replace("tab-0b7c", "tab-1b7c")
                .replace("pane-0b7c", "pane-1b7c"),
        );
        let folder = second.parent().unwrap();
        let mode = |mode| {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o555);
        if std::fs::write(folder.join("probe"), b"").is_ok() {
            // The superuser writes there all the same.
            return;
        }
        for _ in 0..2 {
            let restore = old.start();
            if case == "quit" {
                old.assert_unsaved(&restore, 2, case);
            } else {
                assert_waits(&old, &restore, 2, case);
            }
        }
        mode(0o755);
        old.assert_unsaved(&old.start(), 2, case);
    }
}

#[test]
fn two_views_and_the_journal_name_one_result_and_it_comes_back_once() {
    for case in ["open", "quit"] {
        let old = old(case, false);
        old.write(
            "8aa853d6-14d7-4b9a-a158-b426608d0bca",
            &old.text()
                .replace("tab-0b7c", "tab-1b7c")
                .replace("pane-0b7c", "pane-1b7c"),
        );
        let entry = json!({"version": 1, "outputPdfPath": old.file, "completedAtMs": 1});
        std::fs::write(testing::journal(&old.profile), json!([entry]).to_string()).unwrap();
        for _ in 0..2 {
            old.assert_unsaved(&old.start(), 2, case);
            assert!(!testing::journal(&old.profile).exists());
        }
    }
}

#[test]
fn a_result_on_the_list_of_files_not_reopened_comes_back_in_a_tab() {
    let old = old("quit", false);
    old.list_as_not_reopened();
    for _ in 0..2 {
        let restore = old.start();
        old.assert_unsaved(&restore, 1, "not reopened");
        assert!(restore.claim.windows[0].workspace.not_reopened.is_none());
    }
}

/// Closing asks, and Save As writes the result where the reader wants it.
#[gpui::test]
fn closing_a_taken_over_scan_cleanup_result_asks_and_save_as_writes_it(
    cx: &mut gpui::TestAppContext,
) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    for (case, space) in [
        ("open", true),
        ("quit", true),
        ("open", false),
        ("edit", false),
        ("clean", false),
        ("quit", false),
    ] {
        let old = old(case, false);
        let restore = if space {
            old.start()
        } else {
            old.start_without_space()
        };
        let (_, recovered) = restore.recovered.into_iter().next().expect("a document");
        let recovered = recovered.ok().unwrap();
        if case == "clean" {
            std::fs::remove_file(&old.file).unwrap();
        }
        let shared = cx.update(|cx| {
            let options = test_session(cx);
            let doc = document::recovered(recovered.source, recovered.edits, recovered.notes, cx);
            let working = doc.read(cx).view_path();
            let opened = cx.global::<Session>().readers.inert_pdf(working, page);
            let mut seed = Seed::opened(Ok(opened));
            seed.tab.shared = Some(doc.clone());
            window::open(options, vec![seed], None, cx);
            doc
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| *workspaces(cx).last().unwrap());
        cx.update(quit);
        cx.run_until_parked();
        let viewer = handle
            .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
            .unwrap();
        assert_eq!(
            cx.read(|cx| viewer.read(cx).dialog_kind()),
            Some("confirm-close"),
            "{case}"
        );
        cx.simulate_keystrokes(handle.window(), "down enter");
        assert!(cx.did_prompt_for_new_path(), "{case}");
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        let target = old.profile.join("Saved.pdf");
        let ticket = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let choice = document::FailedSave::SaveAs {
                    path: target.clone(),
                    fact: None,
                    content: None,
                };
                doc.begin_save(choice, "", std::sync::Arc::from([]), cx)
                    .unwrap()
                    .unwrap()
            })
        });
        let done = ticket.run();
        cx.update(|cx| {
            shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
            assert!(!shared.read(cx).dirty());
        });
        assert_eq!(std::fs::read(&target).unwrap(), old.bytes);
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

/// The window of a start on a full disk: closing the tab or quitting asks, the window's own checkpoint names
/// the result again, and a start with space takes it over. A result the reader discards does not come back.
#[gpui::test]
fn the_window_of_a_result_without_a_copy_asks_and_names_it_again(cx: &mut gpui::TestAppContext) {
    for case in CASES {
        for discard in [false, true] {
            let old = old(case, false);
            let restore = old.start_without_space();
            let recovered = restore.recovered.values().next().unwrap().as_ref();
            let edits = &recovered.unwrap_or_else(|_| panic!("{case}")).edits;
            let view = edits.working().map(|lease| lease.path.clone());
            let view = view.unwrap_or_else(|| old.file.clone());
            let (writes, windows, _opened) = cx.update(|cx| {
                let options = test_session(cx);
                let page = crate::layout::PageBox {
                    view_box: [0., 0., 612., 792.],
                    rotation: 0,
                    user_unit: 1.,
                };
                let opened = cx.global::<Session>().readers.inert_pdf(view, page);
                let (sender, writes) = mpsc::channel();
                let mut writer = Writer::start(old.checkpoints.clone());
                writer.sender = sender;
                cx.global_mut::<Session>().writer = Some(writer);
                let windows = restore_windows(restore, &old.checkpoints, &options, cx);
                (writes, windows, opened)
            });
            cx.run_until_parked();
            assert_eq!(windows.len(), 1, "{case}");
            assert!(
                !old.checkpoint("7aa853d6-14d7-4b9a-a158-b426608d0bca")
                    .exists()
            );
            let handle = cx.read(|cx| *workspaces(cx).last().unwrap());
            let viewer = handle
                .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
                .unwrap();
            let shared = cx.read(|cx| viewer.read(cx).owner().cloned().unwrap());
            cx.read(|cx| {
                let shared = shared.read(cx);
                assert!(shared.dirty() && shared.requires_save_as, "{case}");
                assert_eq!(shared.published_path(), Some(old.file.as_path()), "{case}");
            });
            cx.update(write_checkpoints);
            cx.run_until_parked();
            write_queued(&writes, &old.checkpoints);
            let found = old.checkpoints.read_all().unwrap();
            assert_eq!(found.len(), 1, "{case}");
            let stored = found[0].1.as_ref().unwrap().as_ref().unwrap();
            let named = &stored.workspace.tabs[0];
            assert_eq!(named.source_ref.as_deref(), old.file.to_str(), "{case}");
            assert_eq!(named.requires_save_as_on_first_save, Some(true), "{case}");
            cx.update(quit);
            cx.run_until_parked();
            assert_eq!(
                cx.read(|cx| viewer.read(cx).dialog_kind()),
                Some("confirm-close"),
                "{case}"
            );
            cx.simulate_keystrokes(handle.window(), "escape");
            if discard {
                shared.update(cx, |doc, cx| doc.discard_for_restart(cx));
                cx.update(write_checkpoints);
                cx.run_until_parked();
                write_queued(&writes, &old.checkpoints);
            }
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
            drop(shared);
            let restore = old.start();
            if discard {
                assert!(restore.recovered.is_empty(), "{case}");
                assert_eq!(restore.claim.documents(), 0, "{case}");
            } else {
                old.assert_unsaved(&restore, 1, case);
            }
        }
    }
}
