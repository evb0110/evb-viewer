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

/// What the old app leaves of a result: opened, with unsaved drafts, with changed bytes, and after a
/// normal quit, which removes its copies.
const CASES: [&str; 4] = ["open", "drafts", "edit", "quit"];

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
        assert!(bring_in_from(&self.profile, &self.temp, &self.checkpoints).is_empty());
        claim(&self.checkpoints).unwrap()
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
        for failing in 1..=3 {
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
    let mut checkpoint: serde_json::Value = serde_json::from_str(&old.text()).unwrap();
    checkpoint["tabs"] = json!({});
    let layout = &mut checkpoint["layout"]["checkpoint"];
    layout["tabs"] = json!([]);
    layout["panes"][0]["tabIds"] = json!([]);
    layout["panes"][0]["activeTabId"] = json!(null);
    layout["activeTabId"] = json!(null);
    layout["notReopened"] = json!([{"fileName": NAME, "sourceRef": old.file}]);
    old.write(
        "7aa853d6-14d7-4b9a-a158-b426608d0bca",
        &checkpoint.to_string(),
    );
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
    for case in ["open", "quit"] {
        let old = old(case, false);
        let restore = old.start();
        let (_, recovered) = restore.recovered.into_iter().next().expect("a document");
        let recovered = recovered.ok().unwrap();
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
