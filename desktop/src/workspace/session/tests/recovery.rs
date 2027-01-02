//! What the next start finds after a crash: the session files are real, and so is the kill.
use super::*;
use crate::{pilot_edit::NoteDraft, store::drill::testing as drill, workspace::recent};
use gpui::{TestAppContext, VisualTestContext};
use std::{io, path::PathBuf, process::Command, time::Duration};

const ROOT_ENV: &str = "EVB_MOVE_DRILL_ROOT";
const SIBLING_ENV: &str = "EVB_MOVE_DRILL_SIBLING";
const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

/// A session over the store in `root`, whose checkpoint writer the test plays.
struct Disk {
    root: PathBuf,
    store: Store,
    options: Options,
    ledger: Ledger,
    jobs: mpsc::Receiver<Job>,
}

impl Disk {
    fn open(root: &Path, cx: &mut TestAppContext) -> Self {
        let store = Store::open(&root.join("store")).unwrap();
        let ledger = Ledger::new(Checkpoints::new(store.clone()));
        let (sender, jobs) = mpsc::channel();
        let options = cx.update(|cx| {
            let options = test_session(cx);
            cx.global_mut::<Session>().store = Some(store.clone());
            cx.global_mut::<Session>().writer = Some(Writer {
                sender,
                ledger: ledger.clone(),
            });
            options
        });
        Self {
            root: root.to_owned(),
            store,
            options,
            ledger,
            jobs,
        }
    }

    fn seed(&self, name: &str, note: Option<NoteDraft>, cx: &mut App) -> Seed {
        let path = self.root.join(name);
        if !path.exists() {
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        }
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), PAGE);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(self.store.clone()));
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        // The document records a note by its tab, as when the reader types it.
        let tab = crate::workspace::model::new_id("tab");
        shared.update(cx, |shared, cx| shared.set_note(&tab, note.clone(), cx));
        seed.tab.tab_id = Some(tab);
        seed.tab.shared = Some(shared);
        seed.tab.notes = note.into_iter().collect();
        seed
    }

    /// Lets every delay pass and every queued write reach the disk.
    fn settle(&self, cx: &mut TestAppContext) {
        for _ in 0..10 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
            for job in self.jobs.try_iter() {
                self.ledger.perform(job);
            }
        }
    }

    /// Starts from the files, with readers that need no engine thread.
    fn restore(&self, cx: &mut TestAppContext) {
        let restore = claim_reading(&self.ledger.checkpoints, &Waiting::default(), |_| {
            Box::new(|index| (index == 0).then_some(PAGE))
        })
        .unwrap();
        let _readers = cx.update(|cx| {
            // A new process.
            cx.global_mut::<Session>().orderly_end = false;
            let readers = cx.global::<Session>().readers.clone();
            let working = restore.recovered.values().flatten();
            // An interrupted export can still hold the file of a tab.
            let mut held: Vec<_> = working
                .map(|found| {
                    let working = found.edits.working().map(|lease| lease.path.clone());
                    working.unwrap_or_else(|| found.source.clone())
                })
                .filter(|path| path.exists())
                .map(|path| readers.inert_pdf(path, PAGE))
                .collect();
            for tab in restore.claim.windows.iter().flat_map(|w| &w.workspace.tabs) {
                if let Some(path) = tab.source_ref.as_ref().filter(|it| Path::new(it).exists()) {
                    held.push(readers.inert_pdf(path.into(), PAGE));
                }
            }
            let windows = restore_windows(restore, &self.ledger.checkpoints, &self.options, cx);
            drop(windows);
            held
        });
        self.settle(cx);
    }

    /// The tabs of every window: the file each shows and the text of its open note.
    fn shown(&self, cx: &TestAppContext) -> Vec<Vec<(String, Option<String>)>> {
        cx.read(|cx| {
            let mut windows: Vec<_> = workspaces(cx)
                .iter()
                .map(|window| {
                    let tabs = window.read(cx).unwrap().agent_tabs().1;
                    tabs.iter()
                        .map(|tab| {
                            let viewer = tab.3.read(cx);
                            let note = viewer.note_draft(cx).map(|note| note.text);
                            (viewer.title(cx), note)
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            windows.sort();
            windows
        })
    }
}

fn written(text: &str) -> NoteDraft {
    let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
    note.text = text.into();
    note
}

/// The process ends: every window is gone and nothing is retired.
fn end(cx: &mut TestAppContext) {
    cx.update(|cx| {
        for window in workspaces(cx) {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
    });
    cx.run_until_parked();
}

fn copy_files(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

fn session_files(root: &Path) -> PathBuf {
    root.join("store").join(checkpoint::WORKSPACES_DIR)
}

fn close_one(cx: &mut TestAppContext) {
    let handle = cx.read(|cx| workspaces(cx)[0]);
    handle
        .update(cx, |workspace, window, cx| {
            workspace.finish_close(cx);
            window.remove_window();
        })
        .unwrap();
}

#[gpui::test]
fn closed_windows_stay_closed_when_the_writer_stops(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("stopped-writer");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        for name in ["One.pdf", "Two.pdf", "Three.pdf"] {
            let seed = disk.seed(name, None, cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
        }
    });
    disk.settle(cx);
    assert_eq!(disk.ledger.checkpoints.read_all().unwrap().len(), 3);
    close_one(cx);
    let accepted = disk.jobs.try_recv().unwrap();
    drop(disk.jobs);
    drop(accepted);
    cx.run_until_parked();
    assert_eq!(disk.ledger.checkpoints.read_all().unwrap().len(), 2);
    close_one(cx);
    cx.run_until_parked();
    assert_eq!(disk.ledger.checkpoints.read_all().unwrap().len(), 1);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn restart_waits_for_a_failed_window_removal(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("restart-removal");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        for name in ["One.pdf", "Two.pdf"] {
            let seed = disk.seed(name, None, cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
        }
    });
    disk.settle(cx);
    drill::on("workspace-remove", || Err(io::Error::other("held")));
    close_one(cx);
    let drain = |cx: &mut TestAppContext| {
        let result = cx.update(|cx| checkpoints_written(cx));
        for job in disk.jobs.try_iter() {
            disk.ledger.perform(job);
        }
        result.now_or_never().unwrap().unwrap()
    };
    assert!(!drain(cx), "restart would restore a closed window");
    assert_eq!(cx.read(restart_hold_key), "errors.workspace.openTabsTitle");
    drill::clear();
    assert!(drain(cx));
    assert_eq!(disk.ledger.checkpoints.read_all().unwrap().len(), 1);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

fn kill_at_marker(mut command: Command, marker: &Path, step: &str) {
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !marker.exists() {
        assert!(child.try_wait().unwrap().is_none(), "the child ended early");
        assert!(std::time::Instant::now() < deadline, "{step} never came");
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

#[gpui::test]
fn checkpoint_drill_child(cx: &mut TestAppContext) {
    let Some(root) = std::env::var_os(ROOT_ENV).map(PathBuf::from) else {
        return;
    };
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seed = disk.seed("Saved.pdf", Some(written("Last draft")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    let (window, saved) = disk.ledger.checkpoints.read_all().unwrap().pop().unwrap();
    let mut replacement = saved.unwrap().unwrap();
    replacement.workspace.captured_at = -1;
    let ledger = disk.ledger;
    std::thread::spawn(move || {
        drill::on("manifest-temp-written", || {
            drill::point("checkpoint-replace")
        });
        ledger.perform(Job::Write {
            window,
            stored: Box::new(replacement),
            written: None,
            tag: None,
        });
    })
    .join()
    .unwrap();
    panic!("checkpoint replacement did not pause");
}

#[gpui::test]
fn killing_the_writer_before_replace_restores_the_last_checkpoint(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("killed-checkpoint");
    let marker = root.join("drill-marker");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "workspace::session::tests::recovery::checkpoint_drill_child",
            "--exact",
            "--test-threads=1",
        ])
        .env(ROOT_ENV, &root)
        .env(drill::PAUSE_ENV, "checkpoint-replace")
        .env(drill::MARKER_ENV, &marker);
    kill_at_marker(command, &marker, "checkpoint-replace");
    let disk = Disk::open(&root, cx);
    let mut files = disk.ledger.checkpoints.read_all().unwrap();
    assert_eq!(files.len(), 1);
    let saved = files.pop().unwrap().1.unwrap().unwrap();
    assert_ne!(saved.workspace.captured_at, -1);
    disk.restore(cx);
    assert_eq!(
        disk.shown(cx),
        vec![vec![(
            "Saved.pdf".to_owned(),
            Some("Last draft".to_owned())
        )]]
    );
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// The process that is killed at one step of the move. Its first window can
/// neither delete its file nor, as the parent plays it, write it again.
#[gpui::test]
fn move_drill_child(cx: &mut TestAppContext) {
    let Some(root) = std::env::var_os(ROOT_ENV).map(PathBuf::from) else {
        return;
    };
    let sibling = std::env::var_os(SIBLING_ENV).is_some();
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let mut seeds = vec![disk.seed("Moved.pdf", Some(written("Written before the move")), cx)];
        if sibling {
            seeds.push(disk.seed("Stays.pdf", None, cx));
        }
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    copy_files(&session_files(&root), &root.join("before"));
    drill::on("workspace-remove", || Err(io::Error::other("held")));
    let source = cx.read(|cx| workspaces(cx)[0]);
    source
        .update(cx, |workspace, window, cx| {
            let tab = workspace.agent_tabs().1[0].0.clone();
            assert!(workspace.activate_tab(&tab, window, cx));
            workspace.transfer(&tab, window::Target::NewWindow, window, cx);
        })
        .unwrap();
    disk.settle(cx);
    panic!("the move finished without reaching that step");
}

/// A08.02: a kill at each step of a move, also when the file of the window the tab left stays on disk.
/// The next start opens the tab once, with its unsaved note, and a finished move stays finished.
#[gpui::test]
fn a_killed_move_opens_the_tab_once_in_the_window_that_holds_it(cx: &mut TestAppContext) {
    let committed = "transfer-committed";
    for (sibling, step) in [
        (false, "transfer-destination-written"),
        (true, "transfer-destination-written"),
        (true, "transfer-source-written"),
        (false, committed),
        (true, committed),
    ] {
        let root = crate::store::testing::scratch(&format!("killed-move-{sibling}-{step}"));
        let marker = root.join("drill-marker");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "workspace::session::tests::recovery::move_drill_child",
                "--exact",
                "--test-threads=1",
            ])
            .env(ROOT_ENV, &root)
            .env(drill::PAUSE_ENV, format!("workspace:{step}"))
            .env(drill::MARKER_ENV, &marker);
        if sibling {
            command.env(SIBLING_ENV, "1");
        }
        kill_at_marker(command, &marker, step);
        if sibling && step == committed {
            // The first window's write without the tab failed as well.
            copy_files(&root.join("before"), &session_files(&root));
        }
        assert_eq!(std::fs::read_dir(session_files(&root)).unwrap().count(), 2);

        let disk = Disk::open(&root, cx);
        // Still held: the restored windows, too, leave the files they came from behind.
        drill::on("workspace-remove", || Err(io::Error::other("held")));
        let moved = (
            "Moved.pdf".to_owned(),
            Some("Written before the move".to_owned()),
        );
        let mut expected = vec![vec![moved]];
        if sibling {
            let stays = ("Stays.pdf".to_owned(), None);
            if step == "transfer-destination-written" {
                expected[0].push(stays);
            } else {
                expected.push(vec![stays]);
            }
        }
        for _ in 0..2 {
            disk.restore(cx);
            assert_eq!(disk.shown(cx), expected, "{step}");
            end(cx);
        }
        drill::clear();
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// A08.01: a working copy one start could not open comes back in the tab that lost it, and only there.
#[gpui::test]
fn work_that_could_not_be_opened_returns_to_the_tab_that_lost_it(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("lost-and-found");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written("Found again")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    let files = disk.ledger.checkpoints.read_all().unwrap();
    let stored = files[0].1.clone().unwrap().unwrap();
    let directory = stored.directories.values().next().unwrap().clone();
    let manifest = DocumentDirectory::open(&disk.store, &directory)
        .unwrap()
        .path("manifest.json");
    let aside = root.join("manifest.aside");
    end(cx);
    std::fs::rename(&manifest, &aside).unwrap();
    disk.restore(cx);
    let from_disk = vec![vec![("Book.pdf".to_owned(), None)]];
    assert_eq!(disk.shown(cx), from_disk);
    end(cx);
    std::fs::rename(&aside, &manifest).unwrap();
    disk.restore(cx);
    let found = vec![vec![(
        "Book.pdf".to_owned(),
        Some("Found again".to_owned()),
    )]];
    assert_eq!(disk.shown(cx), found);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn retry_brings_back_the_missing_draft_without_a_restart(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("draft-retry");
    let disk = Disk::open(&root, cx);
    let book = root.join("Book.pdf");
    std::fs::copy("tests/fixtures/print/marked-two-page.pdf", &book).unwrap();
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written("My draft")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);
    let id = disk.store.document_ids().unwrap().pop().unwrap();
    let manifest = DocumentDirectory::open(&disk.store, &id)
        .unwrap()
        .path("manifest.json");
    let aside = root.join("manifest.aside");
    std::fs::rename(&manifest, &aside).unwrap();
    disk.restore(cx);
    assert_eq!(disk.shown(cx)[0][0].1, None);
    std::fs::rename(&aside, &manifest).unwrap();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| window.draw(cx).clear(cx));
    let retry = view.debug_bounds("toast-action-retry-work").unwrap();
    view.simulate_click(retry.center(), gpui::Modifiers::none());
    disk.settle(cx);
    assert_eq!(disk.shown(cx)[0][0].1.as_deref(), Some("My draft"));
    assert!(cx.read(|cx| handle.read(cx).unwrap().notice_texts().is_empty()));
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Opening the file of recovered edits by its path says that it changed only when it did.
#[gpui::test]
fn a_recovered_file_opened_again_is_changed_only_when_it_is(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("recovered-reopen");
    let disk = Disk::open(&root, cx);
    let book = root.join("Book.pdf");
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written("Mine")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);
    // A change time this young proves nothing yet.
    crate::store::drill::testing::let_time_pass();
    disk.restore(cx);
    let owner = cx.read(|cx| documents(cx).next().unwrap());
    let changed = |cx: &TestAppContext| {
        let grant = Grant::acquire(book.clone()).unwrap();
        cx.read(|cx| {
            let doc = owner.read(cx);
            assert!(doc.shows(&grant));
            doc.changed_on_disk(&grant)
        })
    };
    assert!(!changed(cx));
    // Same size and time: only the change time tells.
    let modified = book.metadata().unwrap().modified().unwrap();
    std::fs::write(&book, b"%PDF-1.5\n").unwrap();
    let file = std::fs::File::options().write(true).open(&book).unwrap();
    file.set_modified(modified).unwrap();
    assert!(changed(cx));
    drill::clear();
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Another program changed the file while the app was away. Edits whose own version is stored show on that
/// one; edits nobody can place stay stored. The reader hears which of the two it is, and where they are.
#[gpui::test]
fn a_file_changed_while_away_names_what_became_of_the_edits(cx: &mut TestAppContext) {
    for own_version in [true, false] {
        let root = crate::store::testing::scratch(&format!("changed-away-{own_version}"));
        let disk = Disk::open(&root, cx);
        cx.update(|cx| {
            let seed = disk.seed("Book.pdf", Some(written("Mine")), cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
        });
        disk.settle(cx);
        end(cx);
        let files = disk.ledger.checkpoints.read_all().unwrap();
        let stored = files[0].1.clone().unwrap().unwrap();
        let id = stored.directories.values().next().unwrap().clone();
        // Whether a copy was made at once depends on this disk and its room.
        let mut directory = DocumentDirectory::open(&disk.store, &id).unwrap();
        let place = directory.path("manifest.json").parent().unwrap().to_owned();
        if own_version && directory.snapshot().current.is_none() {
            let copy = directory.copy_path();
            std::fs::copy(root.join("Book.pdf"), &copy).unwrap();
            directory.adopt_copy(&copy).unwrap();
        }
        drop(directory);
        if !own_version {
            let manifest = place.join("manifest.json");
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            let fields = record.as_object_mut().unwrap();
            fields.retain(|name, _| name != "current" && !name.starts_with("evbOpened"));
            std::fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
        }
        let book = root.join("Book.pdf");
        let original = std::fs::read(&book).unwrap();
        let modified = book.metadata().unwrap().modified().unwrap();
        std::fs::write(&book, b"%PDF-1.4\nanother version\n").unwrap();

        // Before checking whether the edits fit, the changed file has to be copied.
        for full in [!own_version, false, false] {
            if full {
                drill::on("recovery-copy", || Err(io::ErrorKind::StorageFull.into()));
            }
            disk.restore(cx);
            drill::clear();
            let note = own_version.then(|| "Mine".to_owned());
            assert_eq!(disk.shown(cx), [[("Book.pdf".to_owned(), note)]]);
            let key = if full {
                "errors.workspace.unsavedWorkKeptDescription"
            } else if own_version {
                "errors.workspace.earlierVersionShownDescription"
            } else {
                "errors.workspace.changesDoNotFitDescription"
            };
            let (notices, expected) = cx.read(|cx| {
                (
                    workspaces(cx)[0].read(cx).unwrap().notice_texts(),
                    window::restore_notice(key, &place, "Book.pdf", true, cx),
                )
            });
            assert_eq!(notices, [expected]);
            assert!(checkpoint::holds_unsaved_work(disk.store.root(), &id));
            end(cx);
        }
        if !own_version {
            std::fs::write(&book, original).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&book)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            disk.restore(cx);
            assert_eq!(
                disk.shown(cx),
                [[("Book.pdf".to_owned(), Some("Mine".to_owned()))]]
            );
            end(cx);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn a_missing_export_keeps_its_tab_page_and_recent_entry_until_recovery(cx: &mut TestAppContext) {
    let export = crate::output::Interrupted::of("one.pdf");
    let path = &export.target;
    std::fs::remove_file(path).unwrap();
    let (found, groups) = crate::output::pending([export.root.as_path()]);
    assert!(found.problems.is_empty());
    assert!(!recent::is_missing(path));
    assert!(crate::store::lease::lock_destination(path).is_err());
    #[cfg(unix)]
    let alias = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let path = &{
        let link = alias.path().join("alias");
        std::os::unix::fs::symlink(path.parent().unwrap(), &link).unwrap();
        assert!(recent::is_missing(&alias.path().join("one.pdf")));
        link.join(path.file_name().unwrap())
    };
    assert!(!recent::is_missing(path));
    let stored = Stored {
        directories: BTreeMap::new(),
        partial: false,
        workspace: checkpoint::Workspace {
            version: 1,
            captured_at: 1,
            active_pane_id: None,
            active_tab_id: None,
            layout: None,
            sidebar_open: None,
            assistant_open: None,
            panes: vec![],
            native_placement: None,
            not_reopened: None,
            restoring: false,
            tabs: vec![TabState {
                tab_id: "waiting".to_owned(),
                source_ref: Some(path.display().to_string()),
                current_page: Some(3),
                ..Default::default()
            }],
        },
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seeds = window::seeds(
            &stored,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &export.root,
            cx,
        );
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let tab = cx.read(|cx| {
        workspaces(cx)[0].read(cx).unwrap().agent_tabs().1[0]
            .3
            .clone()
    });
    assert_eq!(
        cx.read(|cx| tab.read(cx).silent_file().map(Path::to_owned)),
        Some(path.clone())
    );
    for records in groups.into_values() {
        assert!(crate::output::settle(records, ()).problems.is_empty());
    }
    assert_eq!(std::fs::read(path).unwrap(), b"old one.pdf");
    crate::store::lease::lock_destination(path).unwrap();
    let _reader = cx.update(|cx| {
        cx.global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![PAGE; 5])
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = tab.read(cx);
        assert!(viewer.opened_ok());
        assert_eq!(
            viewer.checkpoint_tab("waiting", "pane", cx).current_page,
            Some(3)
        );
    });
    std::fs::remove_file(path).unwrap();
    assert!(recent::is_missing(path));
}

#[gpui::test]
fn export_notices_deduplicate_only_the_same_receipt(cx: &mut TestAppContext) {
    let first = crate::output::Interrupted::new();
    let second = crate::output::Interrupted::new();
    let receipt = |export: &crate::output::Interrupted| {
        crate::output::recover([export.root.as_path()])
            .messages(&crate::shell::catalog::Strings::default())
            .into_iter()
            .find_map(|(_, receipt)| receipt)
            .unwrap()
    };
    let a = receipt(&first);
    let b = receipt(&second);
    cx.update(|cx| {
        let options = test_session(cx);
        window::open(options, vec![], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.push_notices(
                    [
                        ("same message".into(), Some(a.clone())),
                        ("same message".into(), Some(a)),
                        ("same message".into(), Some(b)),
                        ("same message".into(), None),
                    ],
                    true,
                    None,
                    cx,
                );
                assert_eq!(
                    workspace
                        .notice_texts()
                        .iter()
                        .filter(|text| text.as_str() == "same message")
                        .count(),
                    3
                );
            })
            .unwrap();
    });
}

/// Three tabs of one window on drives that do not answer. The unsaved work that is whole in the store shows
/// at once. The other two tabs wait, and nothing asks their drives before the reader does.
#[gpui::test]
fn a_tab_on_a_silent_drive_waits_until_the_reader_asks_again(cx: &mut TestAppContext) {
    use crate::store::reach::{self, drills};
    let root = crate::store::testing::scratch("silent-tabs");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seeds = vec![
            disk.seed("Here.pdf", Some(written("On this computer")), cx),
            disk.seed("Far.pdf", Some(written("On the drive")), cx),
            disk.seed("Plain.pdf", None, cx),
        ];
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    end(cx);
    let mut files = std::collections::BTreeSet::from([root.join("Plain.pdf")]);
    let mut far = None;
    for id in disk.store.document_ids().unwrap() {
        files.extend(disk.store.files_of(&id));
        let mut directory = DocumentDirectory::open(&disk.store, &id).unwrap();
        let manifest = directory.path("manifest.json");
        let destination = directory.snapshot().destination.clone().unwrap();
        if destination.ends_with("Here.pdf") {
            // Whether a copy was made at once depends on this disk and its room.
            if directory.snapshot().current.is_none() {
                let copy = directory.copy_path();
                std::fs::copy(root.join("Here.pdf"), &copy).unwrap();
                directory.adopt_copy(&copy).unwrap();
            }
        } else if destination.ends_with("Far.pdf") {
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            record.as_object_mut().unwrap().remove("current");
            std::fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
            far = Some(id);
        }
    }
    let far = far.unwrap();
    let drives: Vec<_> = files.iter().map(|file| drills::Dead::new(file)).collect();
    // The inspection of the store asks for all of them first.
    assert_eq!(reach::silent(files.clone()), files);

    let tab = |place: usize, cx: &TestAppContext| {
        cx.read(|cx| {
            let window = workspaces(cx)[0].read(cx).unwrap();
            window.agent_tabs().1[place].3.clone()
        })
    };
    let state = |place: usize, cx: &TestAppContext| {
        let viewer = tab(place, cx);
        cx.read(|cx| {
            let viewer = viewer.read(cx);
            (viewer.silent(), viewer.has_document_or_cold())
        })
    };
    let waits = |unsaved| {
        let silent = crate::viewport::Silent {
            unsaved,
            ..Default::default()
        };
        (Some(silent), false)
    };
    let title = |name: &str, note: Option<&str>| (name.to_owned(), note.map(str::to_owned));
    // Without an answer the second start does the same.
    for _ in 0..2 {
        disk.restore(cx);
        assert_eq!(
            disk.shown(cx),
            [[
                title("Here.pdf", Some("On this computer")),
                title("Far.pdf", None),
                title("Plain.pdf", None),
            ]]
        );
        assert_eq!(state(0, cx), (None, true));
        assert_eq!(state(1, cx), waits(true));
        assert_eq!(state(2, cx), waits(false));
        assert!(checkpoint::holds_unsaved_work(disk.store.root(), &far));
        end(cx);
    }
    disk.restore(cx);

    let ask = |place: usize, cx: &mut TestAppContext| {
        let viewer = tab(place, cx);
        cx.update(|cx| {
            ask_drive_reading(
                &viewer,
                |_| Box::new(|index| (index == 0).then_some(PAGE)),
                cx,
            );
        });
        disk.settle(cx);
    };
    ask(1, cx);
    assert_eq!(state(1, cx), waits(true));
    drop(drives);
    disk.settle(cx);
    assert_eq!(state(1, cx), waits(true));
    let _readers: Vec<_> = cx.update(|cx| {
        let readers = cx.global::<Session>().readers.clone();
        let open = files
            .iter()
            .map(|file| readers.inert_pdf(file.clone(), PAGE));
        open.collect()
    });
    ask(1, cx);
    assert_eq!(state(1, cx), (None, true));
    assert_eq!(state(2, cx), waits(false));
    ask(2, cx);
    assert_eq!(state(2, cx), (None, true));
    assert_eq!(
        disk.shown(cx),
        [[
            title("Here.pdf", Some("On this computer")),
            title("Far.pdf", Some("On the drive")),
            title("Plain.pdf", None),
        ]]
    );
    end(cx);
    files.iter().for_each(|file| drills::next_start(file));
    std::fs::remove_dir_all(root).unwrap();
}

/// Both the startup claim and the automatic wake must use the same draft owner, not a
/// fresh reader of the file after the interrupted export relinquishes its reservation.
fn draft_after_export_restores(cx: &mut TestAppContext, linked: bool, failed: bool) {
    use crate::history::metadata::Metadata;
    let root = crate::store::testing::scratch("draft-after-export");
    let disk = Disk::open(&root, cx);
    let path = root.join("Book.pdf");
    let bytes = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&path, &bytes).unwrap();
    let bookmarks = vec![
        json!({"title": "Unsaved title", "pageIndex": 0, "pageYRatio": 0.,
        "namedDest": null, "bold": false, "italic": false, "color": null, "items": []}),
    ];
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", None, cx);
        let shared = seed.tab.shared.clone().unwrap();
        let tab = seed.tab.tab_id.clone().unwrap();
        shared.update(cx, |doc, cx| {
            let mut edits = doc.edits.clone().unwrap();
            edits.import_metadata(Metadata {
                bookmarks: Some(vec![]),
                ..Default::default()
            });
            let mut next = edits.metadata().clone();
            next.bookmarks = Some(bookmarks.clone());
            assert!(edits.set_metadata(next).unwrap());
            doc.set_edits(&tab, edits, cx);
        });
        window::open(disk.options.clone(), vec![seed], None, cx);
        if linked {
            let mut seed = disk.seed("Book.pdf", None, cx);
            seed.tab.shared = Some(shared);
            window::open(disk.options.clone(), vec![seed], None, cx);
        }
    });
    disk.settle(cx);
    end(cx);
    let ids = disk.store.document_ids().unwrap();
    assert_eq!(ids.len(), 1);
    let id = &ids[0];
    let directory = DocumentDirectory::open(&disk.store, id).unwrap();
    let manifest = directory.path("manifest.json");
    let mut record: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    // A filesystem which cannot share blocks leaves the edits on the original.
    record.as_object_mut().unwrap().remove("current");
    std::fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
    drop(directory);
    assert!(checkpoint::holds_unsaved_work(disk.store.root(), id));

    let (backup, staged) = crate::output::displaced_original(disk.store.root(), &path);
    assert!(!path.exists());
    let (_, groups) = crate::output::pending([disk.store.root()]);
    assert!(!groups.is_empty());
    disk.restore(cx);
    let viewers = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .flat_map(|handle| handle.read(cx).unwrap().agent_tabs().1)
            .map(|(_, _, _, viewer)| viewer.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(viewers.len(), if linked { 2 } else { 1 });
    cx.read(|cx| {
        for viewer in &viewers {
            assert_eq!(viewer.read(cx).waiting_work(), Some(id.as_str()));
            assert!(viewer.read(cx).owner().is_none());
        }
    });

    if failed {
        // Neither file can now identify the export volume; recovery reports failure.
        std::fs::rename(backup, root.join("old kept.pdf")).unwrap();
        std::fs::rename(staged, root.join("staged kept.pdf")).unwrap();
    }
    for records in groups.into_values() {
        let recovered = crate::output::settle(records, ());
        assert_eq!(!recovered.problems.is_empty(), failed);
    }
    assert!(!crate::store::lease::restoring(&path));
    let _reader = (!failed)
        .then(|| cx.update(|cx| cx.global::<Session>().readers.inert_pdf(path.clone(), PAGE)));

    // No explicit Retry and no second start: the existing arrival timer must wake all owners.
    disk.settle(cx);
    cx.read(|cx| {
        if failed {
            assert!(viewers.iter().all(|v| v.read(cx).silent().is_none()));
            let folder = manifest.parent().unwrap().display().to_string();
            assert!(
                workspaces(cx).iter().any(|window| {
                    window
                        .read(cx)
                        .unwrap()
                        .notice_texts()
                        .iter()
                        .any(|text| text.contains(&folder))
                }),
                "the existing kept-work notice must name the draft"
            );
        } else {
            let shared = viewers[0].read(cx).owner().unwrap();
            for viewer in &viewers {
                assert!(viewer.read(cx).silent().is_none());
                assert_eq!(viewer.read(cx).owner(), Some(shared));
            }
            let mut edits = shared.read(cx).edits.clone().unwrap();
            // The inert reader can leave the recovered bookmark part awaiting a catalog read.
            if edits.metadata_waits() {
                edits.import_metadata(Metadata {
                    bookmarks: Some(vec![]),
                    ..Default::default()
                });
            }
            assert_eq!(edits.metadata().bookmarks.as_ref(), Some(&bookmarks));
            assert!(edits.bookmarks_dirty());
        }
    });
    if !failed {
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    } else {
        assert!(checkpoint::holds_unsaved_work(disk.store.root(), id));
    }
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn export_restore_wakes_the_original_draft(cx: &mut TestAppContext) {
    draft_after_export_restores(cx, false, false);
}

#[gpui::test]
fn failed_export_restore_reports_the_original_draft(cx: &mut TestAppContext) {
    draft_after_export_restores(cx, false, true);
}

#[gpui::test]
fn export_restore_wakes_both_windows_of_the_original_draft(cx: &mut TestAppContext) {
    draft_after_export_restores(cx, true, false);
}

/// Quit asks nothing and waits for nothing when its tabs wait for their drives. It retires the window as
/// always, and the unsaved work of such a tab stays for the next start, whether the drive answers then or not.
#[gpui::test]
fn quit_ends_the_app_while_a_tab_waits_for_its_drive(cx: &mut TestAppContext) {
    use crate::store::reach::{self, drills};
    let root = crate::store::testing::scratch("silent-quit");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seeds = vec![
            disk.seed("Far.pdf", Some(written("On the drive")), cx),
            disk.seed("Plain.pdf", None, cx),
        ];
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    end(cx);
    let mut files = std::collections::BTreeSet::from([root.join("Plain.pdf")]);
    let mut far = None;
    for id in disk.store.document_ids().unwrap() {
        files.extend(disk.store.files_of(&id));
        let directory = DocumentDirectory::open(&disk.store, &id).unwrap();
        let destination = directory.snapshot().destination.clone().unwrap();
        if destination.ends_with("Far.pdf") {
            // Without a copy in the store the work cannot show before the drive answers.
            let manifest = directory.path("manifest.json");
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            record.as_object_mut().unwrap().remove("current");
            std::fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
            far = Some(id);
        }
    }
    let far = far.unwrap();
    let drives: Vec<_> = files.iter().map(|file| drills::Dead::new(file)).collect();
    assert_eq!(reach::silent(files.clone()), files);
    let names = |cx: &TestAppContext| -> Vec<String> {
        let tabs = disk.shown(cx).into_iter().flatten();
        tabs.map(|(name, _)| name).collect()
    };
    let is_silent = |cx: &TestAppContext| {
        cx.read(|cx| {
            let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
            tabs[0].3.read(cx).silent().is_some()
        })
    };
    disk.restore(cx);
    assert_eq!(names(cx), ["Far.pdf", "Plain.pdf"]);
    cx.update(quit);
    disk.settle(cx);
    assert!(cx.read(|cx| workspaces(cx).is_empty()));
    assert!(checkpoint::holds_unsaved_work(disk.store.root(), &far));
    cx.update(cancel_quit);

    // The clean tab went with its window.
    disk.restore(cx);
    assert_eq!(names(cx), ["Far.pdf"]);
    assert!(is_silent(cx));
    end(cx);
    drop(drives);
    files.iter().for_each(|file| drills::next_start(file));
    disk.restore(cx);
    assert_eq!(names(cx), ["Far.pdf"]);
    assert!(!is_silent(cx));
    assert!(checkpoint::holds_unsaved_work(disk.store.root(), &far));
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// A file on a drive that hangs can stay opening for good. The reader leaves such a tab and closes it with the
/// keyboard.
#[gpui::test]
fn a_tab_that_never_finishes_opening_is_left_and_closed_by_keyboard(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("opening-keys");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let names = ["One.pdf", "Two.pdf", "Three.pdf"];
        let seeds = names.map(|name| disk.seed(name, None, cx)).into();
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    end(cx);
    let gates = cx.read(|cx| {
        let readers = &cx.global::<Session>().readers;
        [(); 3].map(|()| readers.push_start_gate())
    });
    disk.restore(cx);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = VisualTestContext::from_window(handle.window(), cx);
    // The shown tab and how many there are.
    let shown = |view: &mut VisualTestContext| {
        view.run_until_parked();
        let shown = handle.update(view, |w, _, cx| {
            let (active, tabs) = w.agent_tabs();
            let place = tabs.iter().position(|tab| Some(tab.0) == active).unwrap();
            assert!(!tabs[place].3.read(cx).has_document_or_cold());
            (place, tabs.len())
        });
        shown.unwrap()
    };
    let (first, count) = shown(&mut view);
    assert_eq!(count, 3);
    view.dispatch_action(crate::shell::commands::NextTab);
    assert_eq!(shown(&mut view), ((first + 1) % 3, 3));
    view.dispatch_action(crate::shell::commands::PreviousTab);
    assert_eq!(shown(&mut view), (first, 3));
    view.dispatch_action(crate::shell::commands::Close);
    assert_eq!(shown(&mut view).1, 2);
    drop(gates);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// A restored tab whose file still opens holds unsaved work. Quit ends the app without it, and the next start
/// brings the work back.
#[gpui::test]
fn quit_ends_the_app_while_recovered_work_still_opens(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("opening-quit");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seeds = vec![disk.seed("Book.pdf", Some(written("Not saved")), cx)];
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    end(cx);
    let id = disk.store.document_ids().unwrap().pop().unwrap();
    let gate = cx.read(|cx| cx.global::<Session>().readers.push_start_gate());
    disk.restore(cx);
    cx.read(|cx| {
        let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
        let viewer = tabs[0].3.read(cx);
        assert!(viewer.owner().is_some() && !viewer.has_document_or_cold());
    });
    cx.update(quit);
    disk.settle(cx);
    assert!(cx.read(|cx| workspaces(cx).is_empty()));
    assert!(checkpoint::holds_unsaved_work(disk.store.root(), &id));
    cx.update(cancel_quit);
    drop(gate);
    disk.settle(cx);

    disk.restore(cx);
    let expected = ("Book.pdf".to_owned(), Some("Not saved".to_owned()));
    assert_eq!(disk.shown(cx), [[expected]]);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn first_draft_receipt_checkpoints_both_windows_before_a_crash(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    let path = root.path().join("Book.pdf");
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let (shared, tab) = cx.update(|cx| {
        // Hold the first draft write until the edit's own checkpoint has drained.
        let writer = cx.global_mut::<Session>().writer.take();
        let first = disk.seed("Book.pdf", None, cx);
        cx.global_mut::<Session>().writer = writer;
        let shared = first.tab.shared.clone().unwrap();
        let tab = first.tab.tab_id.clone().unwrap();
        let mut second = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, PAGE)));
        second.tab.shared = Some(shared.clone());
        for seed in [first, second] {
            window::open(disk.options.clone(), vec![seed], None, cx);
        }
        (shared, tab)
    });
    disk.settle(cx);
    shared.update(cx, |doc, cx| {
        doc.set_note(&tab, Some(written("First edit")), cx)
    });
    disk.settle(cx);
    let records = || {
        let files = disk.ledger.checkpoints.read_all().unwrap();
        assert_eq!(files.len(), 2);
        files
            .into_iter()
            .map(|(_, record)| record.unwrap().unwrap())
    };
    assert!(records().all(|record| record.directories.is_empty()));
    assert!(disk.store.document_ids().unwrap().is_empty());

    let receipt = shared.update(cx, |doc, cx| {
        doc.enable_draft_persistence_for_test();
        doc.flush_drafts(cx)
    });
    disk.settle(cx);
    assert!(receipt.now_or_never().unwrap().unwrap());
    let ids = disk.store.document_ids().unwrap();
    assert_eq!(ids.len(), 1);
    for record in records() {
        assert_eq!(record.workspace.tabs.len(), 1);
        let id = &record.workspace.tabs[0].tab_id;
        assert_eq!(record.directories.get(id), Some(&ids[0]));
    }

    drop(shared);
    end(cx);
    disk.restore(cx);
    assert_eq!(
        disk.shown(cx),
        [
            vec![("Book.pdf".to_owned(), None)],
            vec![("Book.pdf".to_owned(), Some("First edit".to_owned()))],
        ]
    );
    end(cx);
}

/// The drive goes silent after the document opened and before its first edit. The edit is stored without
/// the drive, so nothing holds a Quit, and it comes back.
#[gpui::test]
fn an_edit_is_stored_while_the_drive_of_its_file_is_silent(cx: &mut TestAppContext) {
    use crate::store::reach::drills;
    let root = crate::store::testing::scratch("silent-draft");
    let disk = Disk::open(&root, cx);
    let shared = cx.update(|cx| {
        let seed = disk.seed("Far.pdf", None, cx);
        let shared = seed.tab.shared.clone().unwrap();
        window::open(disk.options.clone(), vec![seed], None, cx);
        shared
    });
    disk.settle(cx);
    assert!(disk.store.document_ids().unwrap().is_empty());
    let file = root.join("Far.pdf");
    let drive = drills::Dead::new(&file);
    let written = cx.update(|cx| {
        let tab = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1[0]
            .0
            .clone();
        shared.update(cx, |shared, cx| {
            shared.set_note(&tab, Some(written("Without the drive")), cx)
        });
        preserve(cx)
    });
    disk.settle(cx);
    assert!(written.now_or_never().unwrap());
    let id = disk.store.document_ids().unwrap().pop().unwrap();
    assert!(checkpoint::holds_unsaved_work(disk.store.root(), &id));
    drop(shared);
    end(cx);
    drive.answer();
    drills::next_start(&file);

    disk.restore(cx);
    let expected = ("Far.pdf".to_owned(), Some("Without the drive".to_owned()));
    assert_eq!(disk.shown(cx), [[expected]]);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Pumps the test executor until the background side-write beside a hanging Save settles, or fails
/// with a clear message at the turn limit.
fn wait_until_kept_beside_save(
    shared: &gpui::Entity<SharedDocument>,
    case: &str,
    cx: &mut TestAppContext,
) {
    for _ in 0..100 {
        cx.run_until_parked();
        if cx.read(|cx| shared.read(cx).is_kept_beside_save()) {
            return;
        }
    }
    panic!("{case}: typed work beside hanging Save was not kept within 100 executor turns");
}

/// The drive goes silent in the middle of a Save, for good. Quit ends the app without that Save, and the next
/// start has the old file and everything that was typed before and during the Save. The last window's close
/// button does the same, and so does a second Quit when the first one waits for the Save the reader chose.
#[gpui::test]
fn quit_ends_the_app_beside_a_save_that_never_ends(cx: &mut TestAppContext) {
    use crate::workspace::{close::Scope, document::SaveIntent};
    for (case, point, closing) in [
        ("proof", "whole-read", None),
        ("early", "s2a-committed", None),
        ("late", "s3-copied", None),
        ("answered", "s3-copied", Some(Scope::Quit)),
        ("window", "s3-copied", None),
    ] {
        if case == "window" && cfg!(target_os = "macos") {
            continue;
        }
        let root = crate::store::testing::scratch(&format!("quit-beside-save-{case}"));
        let disk = Disk::open(&root, cx);
        let file = root.join("Book.pdf");
        let original = crate::whiteboard::build_blank_pdf(2);
        std::fs::write(&file, &original).unwrap();
        if case == "proof" {
            crate::store::fsio::NO_CLONE.set(true);
            crate::store::ROOM.set(Some(false));
            drill::on("whole-read", || Err(io::ErrorKind::Other.into()));
        }
        let shared = cx.update(|cx| {
            let seed = disk.seed("Book.pdf", Some(written("Before the Save")), cx);
            let shared = seed.tab.shared.clone().unwrap();
            register(&shared, cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
            shared
        });
        disk.settle(cx);
        if case == "proof" {
            drill::clear();
            crate::store::ROOM.set(None);
            crate::store::fsio::NO_CLONE.set(false);
        }
        let intent = SaveIntent::SaveAs {
            path: root.join("Copy.pdf"),
            fact: None,
        };
        let revision = crate::engine::file_revision(&file).unwrap();
        let pages = std::sync::Arc::from([PAGE, PAGE]);
        let ticket = shared.update(cx, |shared, cx| {
            shared.begin_save(intent, &revision, pages, cx).unwrap()
        });
        let ticket = ticket.unwrap();
        let (hangs, hung) = mpsc::channel();
        let (answer, answered) = mpsc::channel::<()>();
        let save = std::thread::spawn(move || {
            if case == "proof" {
                drill::let_time_pass();
            }
            drill::on(point, move || {
                hangs.send(()).unwrap();
                let _ = answered.recv();
                std::panic::resume_unwind(Box::new(crate::store::drill::Forced))
            });
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
        });
        hung.recv_timeout(Duration::from_secs(60)).expect(case);
        let handle = cx.read(|cx| workspaces(cx)[0]);
        cx.update(|cx| {
            let viewer = handle.read(cx).unwrap().agent_tabs().1[0].3.clone();
            viewer.update(cx, |viewer, _| viewer.wait_for_save_for_test(closing));
        });
        // A Save that has only begun is waited for.
        cx.update(quit);
        disk.settle(cx);
        assert_eq!(cx.read(|cx| workspaces(cx).len()), 1, "{case}");
        cx.update(|cx| {
            let viewer = handle.read(cx).unwrap().agent_tabs().1[0].3.clone();
            viewer.update(cx, |viewer, cx| {
                viewer.type_note_for_test("During the Save", cx)
            });
        });
        // From then on the tab names the way out.
        let says = |cx: &mut TestAppContext| {
            let tab = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
            let notice = cx.update(|cx| tab.update(cx, |viewer, cx| viewer.notice(cx)));
            notice.is_some_and(|notice| notice.title.contains("start the app again"))
        };
        assert!(!says(cx), "{case}");
        wait_until_kept_beside_save(&shared, case, cx);
        if case == "proof" {
            let id = cx.read(|cx| shared.read(cx).directory().unwrap());
            let dir = disk
                .store
                .root()
                .join(crate::store::manifest::DOCUMENTS_DIR)
                .join(id);
            assert!(std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("drafts-meanwhile-")
                    && std::fs::read_to_string(entry.path())
                        .unwrap()
                        .contains("During the Save")
            }));
        }
        assert!(!says(cx), "{case}");
        cx.update(|cx| shared.update(cx, |shared, _| shared.age_save_for_test()));
        assert!(says(cx), "{case}");
        if case == "window" {
            let mut view = VisualTestContext::from_window(handle.window(), cx);
            view.simulate_close();
        } else {
            cx.update(quit);
        }
        disk.settle(cx);
        assert!(cx.read(|cx| workspaces(cx).is_empty()), "{case}");
        cx.update(cancel_quit);
        drop(shared);

        // The process is over, and with it the Save and its lock on the file.
        drop(answer);
        save.join().unwrap();
        disk.restore(cx);
        let expected = ("Book.pdf".to_owned(), Some("During the Save".to_owned()));
        assert_eq!(disk.shown(cx), [[expected]], "{case}");
        assert_eq!(std::fs::read(&file).unwrap(), original, "{case}");
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// Beside a Save that hangs, the reader types on after the work was written and before the windows close. The
/// quit takes the new words along, or, if they cannot be written, stays and says so.
#[gpui::test]
fn a_quit_beside_a_hanging_save_takes_the_last_words_along(cx: &mut TestAppContext) {
    use crate::{application::shutdown::QuitPreserve, workspace::document::SaveIntent};
    for (case, is_kept) in [
        ("written", true),
        ("hangs", true),
        ("fails", false),
        ("siblings", false),
    ] {
        let root = crate::store::testing::scratch(&format!("last-words-{case}"));
        let disk = Disk::open(&root, cx);
        let file = root.join("Book.pdf");
        std::fs::write(&file, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let before = written("Before the Save");
        let shared = cx.update(|cx| {
            let seed = disk.seed("Book.pdf", Some(before.clone()), cx);
            let shared = seed.tab.shared.clone().unwrap();
            register(&shared, cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
            shared
        });
        disk.settle(cx);
        let intent = SaveIntent::SaveAs {
            path: root.join("Copy.pdf"),
            fact: None,
        };
        let revision = crate::engine::file_revision(&file).unwrap();
        let pages = std::sync::Arc::from([PAGE, PAGE]);
        let ticket = shared.update(cx, |shared, cx| {
            shared.begin_save(intent, &revision, pages, cx).unwrap()
        });
        let ticket = ticket.unwrap();
        let (hangs, hung) = mpsc::channel();
        let (answer, answered) = mpsc::channel::<()>();
        let save = std::thread::spawn(move || {
            drill::on("s3-copied", move || {
                hangs.send(()).unwrap();
                let _ = answered.recv();
                std::panic::resume_unwind(Box::new(crate::store::drill::Forced))
            });
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
        });
        hung.recv_timeout(Duration::from_secs(60)).expect(case);
        let handle = cx.read(|cx| workspaces(cx)[0]);
        let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
        let type_on = |text: &str, cx: &mut App| {
            viewer.update(cx, |viewer, cx| {
                if case == "siblings" {
                    viewer.restore_note_for_test(written(text), cx);
                } else {
                    viewer.type_note_for_test(text, cx);
                }
            });
        };
        cx.update(|cx| {
            viewer.update(cx, |viewer, _| viewer.wait_for_save_for_test(None));
            type_on("During the Save", cx);
            shared.update(cx, |shared, _| shared.age_save_for_test());
            quit(cx);
        });
        // The work is written. The quit still waits for the window's checkpoint.
        wait_until_kept_beside_save(&shared, case, cx);
        assert_eq!(cx.read(|cx| workspaces(cx).len()), 1, "{case}");
        if !is_kept {
            drill::on("meanwhile", || Err(io::Error::other("full")));
        }
        cx.update(|cx| {
            type_on("The last words", cx);
            if case == "hangs" {
                // The earlier answer arrives while the new write has not ended.
                let attempt = cx.global::<Session>().quitting.as_ref().unwrap().attempt;
                let outcome = end_quit(attempt, true, false, cx);
                assert!(matches!(outcome, QuitPreserve::Reconfirm));
                assert_eq!(workspaces(cx).len(), 1);
            }
        });
        disk.settle(cx);
        if !is_kept {
            cx.read(|cx| {
                let toasts = handle.read(cx).unwrap().toasts().read(cx);
                assert!(toasts.item_for_test("quit-preservation-held").is_some());
            });
            // The disk has room again.
            drill::clear();
            cx.update(quit);
            disk.settle(cx);
        }
        assert!(cx.read(|cx| workspaces(cx).is_empty()), "{case}");
        cx.update(cancel_quit);
        drop((shared, viewer));

        // The process is over, and with it the Save and its lock on the file.
        drop(answer);
        save.join().unwrap();
        disk.restore(cx);
        if case != "siblings" {
            let expected = ("Book.pdf".to_owned(), Some("The last words".to_owned()));
            assert_eq!(disk.shown(cx), [[expected]], "{case}");
        }
        cx.read(|cx| {
            let windows = workspaces(cx);
            assert_eq!(windows.len(), 1, "{case}");
            let tabs = windows[0].read(cx).unwrap().agent_tabs().1;
            assert_eq!(tabs.len(), 1, "{case}");
            let restored = tabs[0].3.read(cx);
            let mut texts = restored.open_note_texts(cx);
            if case == "siblings" {
                // Presenting the refusal can refocus the original field. All three must survive.
                texts.sort();
                assert_eq!(
                    texts,
                    ["Before the Save", "During the Save", "The last words"]
                );
            } else {
                assert_eq!(texts, ["The last words"], "{case}");
                assert_eq!(restored.note_draft(cx).unwrap().id(), before.id(), "{case}");
            }
        });
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// After 10 seconds a long Save starts with neutral wording and only advises quitting and
/// restarting once the complete current state (no failed write, no partial draft) is stored
/// beside the Save.
#[gpui::test]
fn a_long_save_notice_advises_quitting_only_when_complete_state_is_kept(cx: &mut TestAppContext) {
    use crate::{
        history::annotations::{Entity, Identity, Kind},
        workspace::document::SaveIntent,
    };
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("long-save-honest-notice");
    let disk = Disk::open(&root, cx);
    let file = root.join("Book.pdf");
    std::fs::write(&file, crate::whiteboard::build_blank_pdf(2)).unwrap();
    let shared = cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written("Before the Save")), cx);
        let shared = seed.tab.shared.clone().unwrap();
        register(&shared, cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
        shared
    });
    disk.settle(cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    // Begin Save, then type a newer note before the Save worker acquires the directory, so
    // `DuringSave` has no place or receipt yet when the 10-second notice appears.
    let intent = SaveIntent::SaveAs {
        path: root.join("Copy.pdf"),
        fact: None,
    };
    let revision = crate::engine::file_revision(&file).unwrap();
    let pages = std::sync::Arc::from([PAGE, PAGE]);
    let ticket = cx.update(|cx| {
        let ticket = shared
            .update(cx, |shared, cx| {
                shared.begin_save(intent, &revision, pages, cx).unwrap()
            })
            .unwrap();
        viewer.update(cx, |viewer, cx| {
            viewer.type_note_for_test("Unsaved note", cx);
        });
        ticket
    });
    cx.run_until_parked();
    let mut early = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(early.try_recv().unwrap(), None);
    shared.update(cx, |shared, cx| {
        shared.age_save_for_test();
        shared.settle_flushes();
        cx.notify();
    });
    assert_eq!(early.try_recv().unwrap(), Some(false));

    // Tab close and update restart stop before preservation. Quit and system
    // end ask for a flush, which must answer without an outer deadline.
    for scope in [
        crate::workspace::close::Scope::Tab,
        crate::workspace::close::Scope::UpdateRestart,
    ] {
        assert!(cx.read(|cx| viewer.read(cx).is_close_blocked(scope, false, cx)));
    }
    let mut stalled = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(stalled.try_recv().unwrap(), Some(false));

    let long_save_title = |cx: &mut TestAppContext| -> String {
        cx.update(|cx| {
            let notice = viewer
                .update(cx, |viewer, cx| viewer.notice(cx))
                .expect("long-save toast must be present");
            assert_eq!(notice.id.as_ref(), "viewer-long-save-test");
            notice.title.to_string()
        })
    };

    // 1. Before DuringSave has written a receipt, the notice must NOT promise recovery or advise quitting.
    assert!(!cx.read(|cx| shared.read(cx).is_kept_beside_save()));
    let before_kept = long_save_title(cx);
    assert!(
        before_kept.starts_with("Saving Book.pdf takes longer than expected."),
        "must start with neutral wording: {before_kept}"
    );
    assert!(
        before_kept.contains("not protected") && !before_kept.contains("quit"),
        "must not promise recovery or advise quitting before drafts are kept: {before_kept}"
    );

    // 2. Run the Save worker until publication stalls (after `during.begin` + `during.write`).
    let (hangs, hung) = mpsc::channel();
    let (answer, answered) = mpsc::channel::<()>();
    let save = std::thread::spawn(move || {
        drill::on("s3-copied", move || {
            hangs.send(()).unwrap();
            let _ = answered.recv();
            std::panic::resume_unwind(Box::new(crate::store::drill::Forced))
        });
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
    });
    hung.recv_timeout(Duration::from_secs(60)).unwrap();
    wait_until_kept_beside_save(&shared, "after-during-write", cx);
    let kept_notice = long_save_title(cx);
    assert!(
        kept_notice.starts_with("Saving Book.pdf takes longer than expected."),
        "must keep neutral opening: {kept_notice}"
    );
    assert!(
        kept_notice.contains("stored on this computer") && kept_notice.contains("quit"),
        "must offer quit-and-restart advice once complete state is kept: {kept_notice}"
    );

    // 3. Place an unprotectable picture so `with_drafts` produces a partial draft (`partial == true`).
    let lease = shared.update(cx, |shared, cx| {
        let generation = shared.generation;
        let lease = shared.reserve_picture(generation, cx).unwrap();
        shared.set_picture(
            &lease,
            Some(Entity {
                kind: Kind::PlacedImage,
                identity: Identity {
                    id: "unprotectable-picture".into(),
                    pdf_ref: None,
                },
                page_index: 0,
                revision: 1,
                persisted_revision: -1,
                deleted: false,
                author: None,
                materialized: false,
                image_data: None,
                fields: Default::default(),
            }),
            cx,
        );
        lease
    });
    cx.run_until_parked();
    let mut partial_flush = cx.update(|cx| shared.update(cx, |shared, cx| shared.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(
        partial_flush.try_recv().unwrap(),
        Some(false),
        "flush_drafts must not claim a partial draft beside a hanging Save is complete"
    );
    assert!(
        !cx.read(|cx| shared.read(cx).is_kept_beside_save()),
        "partial draft must not satisfy is_kept_beside_save"
    );
    let partial_notice = long_save_title(cx);
    assert!(
        partial_notice.contains("not protected") && !partial_notice.contains("quit"),
        "partial draft must not promise recovery or advise quitting: {partial_notice}"
    );

    // 4. Clearing the unprotectable picture restores complete protection.
    cx.update(|cx| {
        shared.update(cx, |shared, cx| shared.set_picture(&lease, None, cx));
    });
    drop(lease);
    cx.run_until_parked();
    let mut complete_flush =
        cx.update(|cx| shared.update(cx, |shared, cx| shared.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(complete_flush.try_recv().unwrap(), Some(true));
    assert!(cx.read(|cx| shared.read(cx).is_kept_beside_save()));
    let recovered_notice = long_save_title(cx);
    assert!(
        recovered_notice.contains("stored on this computer") && recovered_notice.contains("quit"),
        "complete state must restore quit-and-restart advice: {recovered_notice}"
    );

    // 5. Typing while the local disk refuses side writes immediately withdraws the promise.
    drill::on("meanwhile", || Err(io::Error::other("full")));
    viewer.update(cx, |viewer, cx| {
        viewer.type_note_for_test("After disk full", cx);
    });
    cx.run_until_parked();
    assert!(!cx.read(|cx| shared.read(cx).is_kept_beside_save()));
    let failed_notice = long_save_title(cx);
    assert!(
        failed_notice.contains("not protected") && !failed_notice.contains("quit"),
        "failed side write must withdraw recovery promise: {failed_notice}"
    );

    drill::clear();
    let mut retry = cx.update(|cx| shared.update(cx, |doc, cx| doc.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(
        retry.try_recv().unwrap(),
        Some(true),
        "no edit or retry timer"
    );
    assert!(cx.read(|cx| shared.read(cx).is_kept_beside_save()));
    drop(answer);
    save.join().unwrap();
    drop((shared, viewer));
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// The disk of the profile does not take the note about a kept version. A quit says so and stays, and the next
/// one tries again.
#[gpui::test]
fn a_quit_stays_until_a_kept_version_is_written_down(cx: &mut TestAppContext) {
    use crate::store::kept_notices::{self, KeptCause, KeptOriginal};
    let root = crate::store::testing::scratch("kept-note-fails");
    let disk = Disk::open(&root, cx);
    let profile = root.join("profile");
    let list = kept_notices::path(&profile);
    std::fs::create_dir_all(&list).unwrap();
    let kept = KeptOriginal::new(
        &root.join("Book.pdf"),
        root.join("Book (original).pdf"),
        KeptCause::FailedSave,
    );
    cx.update(|cx| {
        cx.global_mut::<Session>().profile = Some(profile);
        let seed = disk.seed("Book.pdf", None, cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
        remember_kept_originals(vec![kept], cx);
    });
    disk.settle(cx);
    cx.update(quit);
    disk.settle(cx);
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        assert!(toasts.item_for_test("quit-preservation-held").is_some());
    });
    std::fs::remove_dir(&list).unwrap();
    cx.update(quit);
    disk.settle(cx);
    assert!(cx.read(|cx| workspaces(cx).is_empty()));
    assert!(
        std::fs::read_to_string(&list)
            .unwrap()
            .contains("Book (original).pdf")
    );
    cx.update(cancel_quit);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// An original recovered at startup goes through the tracked local note path: a Quit waits for
/// its local receipt without queuing behind the reader's folder, holds if the profile disk refuses,
/// and retries on the next Quit.
#[gpui::test]
fn a_quit_waits_for_a_kept_version_recovered_at_startup(cx: &mut TestAppContext) {
    use crate::store::{fsio, kept_notices, manifest, publication};
    let root = crate::store::testing::scratch("startup-kept-note-waits");
    let root = fsio::resolve_destination(&root).unwrap();
    let disk = Disk::open(&root, cx);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let pdf = root.join("Book.pdf");
    std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();

    // First session creates a store directory and workspace checkpoint for Book.pdf.
    cx.update(|cx| {
        cx.global_mut::<Session>().profile = Some(profile.clone());
        let seed = disk.seed("Book.pdf", Some(written("Before crash")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);

    // Simulate an interrupted publish whose displaced original is brought back at the next start.
    let displaced = publication::displaced_path(&pdf);
    std::fs::write(&displaced, b"%PDF-1.4 externally modified before crash\n").unwrap();
    let docs_dir = disk.store.root().join(manifest::DOCUMENTS_DIR);
    let doc_dir = std::fs::read_dir(&docs_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest_path = doc_dir.join(manifest::MANIFEST_NAME);
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    record["pendingPublish"] = serde_json::json!({
        "destination": pdf.to_string_lossy(),
        "witness": "size:999",
    });
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

    // Block the profile's kept-notices file so the initial local receipt fails.
    let list = kept_notices::path(&profile);
    std::fs::create_dir_all(&list).unwrap();
    let _readers = cx.update(|cx| {
        cx.global_mut::<Session>().orderly_end = false;
        cx.global::<Session>().readers.inert_pdf(pdf.clone(), PAGE)
    });

    // Start the session: claim_with recovers the displaced original and surfaces the kept notice.
    let options = disk.options.clone();
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    disk.settle(cx);
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);

    // Quit must hold while the profile disk refuses to store the startup kept-original notice.
    cx.update(quit);
    disk.settle(cx);
    assert_eq!(
        cx.read(|cx| workspaces(cx).len()),
        1,
        "quit must wait for and hold on an unwritten startup kept-original notice"
    );
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        assert!(toasts.item_for_test("quit-preservation-held").is_some());
    });

    // Make the profile writable: the next Quit retries the local receipt and completes.
    std::fs::remove_dir(&list).unwrap();
    cx.update(quit);
    disk.settle(cx);
    assert!(
        cx.read(|cx| workspaces(cx).is_empty()),
        "quit must complete once the local receipt is written"
    );
    let written_list = std::fs::read_to_string(&list).unwrap();
    assert!(
        written_list.contains("Book (original).pdf"),
        "startup kept-original notice must be persisted locally: {written_list}"
    );

    cx.update(cancel_quit);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Even when Quit arrives after startup receives recovered kept-original copies and restores
/// windows, before startup finishes showing notices, Quit still waits for the local receipt and
/// holds if the profile disk refuses.
#[gpui::test]
fn a_quit_before_startup_notices_waits_for_recovered_kept_original_receipt(
    cx: &mut TestAppContext,
) {
    use crate::store::{fsio, kept_notices, manifest, publication};
    let root = crate::store::testing::scratch("startup-kept-note-before-notices");
    let root = fsio::resolve_destination(&root).unwrap();
    let disk = Disk::open(&root, cx);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let pdf = root.join("Book.pdf");
    std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();

    // First session creates a store directory and workspace checkpoint for Book.pdf.
    cx.update(|cx| {
        cx.global_mut::<Session>().profile = Some(profile.clone());
        let seed = disk.seed("Book.pdf", Some(written("Before crash")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);

    // Simulate an interrupted publish whose displaced original is brought back at the next start.
    let displaced = publication::displaced_path(&pdf);
    std::fs::write(&displaced, b"%PDF-1.4 externally modified before crash\n").unwrap();
    let docs_dir = disk.store.root().join(manifest::DOCUMENTS_DIR);
    let doc_dir = std::fs::read_dir(&docs_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest_path = doc_dir.join(manifest::MANIFEST_NAME);
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    record["pendingPublish"] = serde_json::json!({
        "destination": pdf.to_string_lossy(),
        "witness": "size:999",
    });
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

    // Block the profile's kept-notices file and pause start() before notices are shown.
    let list = kept_notices::path(&profile);
    std::fs::create_dir_all(&list).unwrap();
    let (reached_tx, mut reached_rx) = futures::channel::oneshot::channel();
    let (resume_tx, resume_rx) = futures::channel::oneshot::channel();
    let _readers = cx.update(|cx| {
        cx.global_mut::<Session>().orderly_end = false;
        cx.global_mut::<Session>().pause_before_notices = Some((reached_tx, resume_rx));
        cx.global::<Session>().readers.inert_pdf(pdf.clone(), PAGE)
    });

    let options = disk.options.clone();
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    disk.settle(cx);
    assert_eq!(
        reached_rx.try_recv(),
        Ok(Some(())),
        "start must pause after restoring windows and before showing notices"
    );
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);

    // Quit while startup is still paused before notices: it must wait for the receipt and hold.
    cx.update(quit);
    disk.settle(cx);
    assert_eq!(
        cx.read(|cx| workspaces(cx).len()),
        1,
        "quit before startup notices must still wait for and hold on an unwritten kept-original receipt"
    );
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        assert!(toasts.item_for_test("quit-preservation-held").is_some());
    });

    // Unblock the profile while still paused before notices: the next Quit writes the receipt.
    std::fs::remove_dir(&list).unwrap();
    cx.update(quit);
    disk.settle(cx);
    assert!(
        cx.read(|cx| workspaces(cx).is_empty()),
        "quit must complete once the local receipt is written"
    );
    let written_list = std::fs::read_to_string(&list).unwrap();
    assert!(
        written_list.contains("Book (original).pdf"),
        "kept-original evidence must be persisted for the next start: {written_list}"
    );

    let _ = resume_tx.send(());
    disk.settle(cx);
    cx.update(cancel_quit);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Windowless Quit uses the same bounded wait for kept-original receipts as ordinary Quit:
/// a failed receipt holds the quit and opens a front window, and retrying after the profile
/// becomes writable finishes the quit and writes the receipt.
#[gpui::test]
fn a_windowless_quit_waits_for_kept_original_receipt_and_holds_on_failure(cx: &mut TestAppContext) {
    use crate::store::{
        fsio,
        kept_notices::{self, KeptCause, KeptOriginal},
    };
    let root = crate::store::testing::scratch("windowless-kept-note-holds");
    let root = fsio::resolve_destination(&root).unwrap();
    let disk = Disk::open(&root, cx);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let pdf = root.join("Book.pdf");
    let kept_path = root.join("Book (original).pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(&kept_path, b"%PDF-1.4 original\n").unwrap();

    // Open a window with this profile, then close it so the app is running windowless.
    cx.update(|cx| {
        cx.global_mut::<Session>().profile = Some(profile.clone());
        let seed = disk.seed("Book.pdf", None, cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    for handle in cx.read(workspaces) {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }
    disk.settle(cx);
    assert!(cx.read(|cx| workspaces(cx).is_empty()));

    // Block the profile's kept-notices file so the local receipt fails.
    let list = kept_notices::path(&profile);
    std::fs::create_dir_all(&list).unwrap();
    let notice = KeptOriginal::new(&pdf, kept_path, KeptCause::FailedSave);
    cx.update(|cx| remember_kept_originals(vec![notice], cx));
    disk.settle(cx);

    // Windowless Quit must hold on the failed receipt and open a front window with the held toast.
    cx.update(quit);
    disk.settle(cx);
    assert!(
        !cx.read(quit_ended),
        "windowless quit must not end while a kept-original receipt failed"
    );
    assert_eq!(
        cx.read(|cx| workspaces(cx).len()),
        1,
        "held windowless quit must open a front window to tell the reader"
    );
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        assert!(toasts.item_for_test("quit-preservation-held").is_some());
    });

    // Unblock the profile, return to windowless state, and Quit again: the retry succeeds.
    std::fs::remove_dir(&list).unwrap();
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    disk.settle(cx);
    assert!(cx.read(|cx| workspaces(cx).is_empty()));

    cx.update(quit);
    disk.settle(cx);
    assert!(
        cx.read(quit_ended),
        "windowless quit must finish once the kept-original receipt is written"
    );
    let written_list = std::fs::read_to_string(&list).unwrap();
    assert!(
        written_list.contains("Book (original).pdf"),
        "windowless quit retry must persist the kept-original notice: {written_list}"
    );

    cx.update(cancel_quit);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// #3235: a picture that is still being placed comes back where it was, and a cancelled one does not.
#[gpui::test]
fn a_picture_being_placed_comes_back_where_it_was(cx: &mut TestAppContext) {
    for cancelled in [false, true] {
        let root = crate::store::testing::scratch(&format!("placing-{cancelled}"));
        let disk = Disk::open(&root, cx);
        cx.update(|cx| {
            let seed = disk.seed("Book.pdf", None, cx);
            window::open(disk.options.clone(), vec![seed], None, cx);
        });
        cx.run_until_parked();
        let file = root.join("picture.png");
        image::RgbaImage::from_pixel(16, 8, image::Rgba([7, 42, 90, 255]))
            .save(&file)
            .unwrap();
        let handle = cx.read(|cx| workspaces(cx)[0]);
        let mut view = VisualTestContext::from_window(handle.window(), cx);
        view.update(|window, _| window.activate_window());
        view.run_until_parked();
        view.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-shift-i"
        } else {
            "ctrl-shift-i"
        });
        view.run_until_parked();
        view.simulate_path_prompt_response(move |_| Some(vec![file]));
        view.run_until_parked();
        // The first record is written; the quarter turn must reach the disk as well.
        let viewer = view.read(|cx| {
            let tabs = handle.read(cx).unwrap().agent_tabs().1;
            tabs[0].3.clone()
        });
        view.update(|_, cx| viewer.update(cx, |viewer, cx| viewer.rotate_selection(90., cx)));
        if cancelled {
            view.simulate_keystrokes("escape");
        }
        disk.settle(cx);
        end(cx);

        disk.restore(cx);
        let turns = cx.read(|cx| {
            let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
            let viewer = tabs[0].3.read(cx);
            let edits = viewer.shared().and_then(|it| it.read(cx).edits.clone());
            edits.map_or_else(Vec::new, |edits| {
                edits
                    .live()
                    .map(|entity| entity.fields["rotation"].as_f64().unwrap())
                    .collect()
            })
        });
        assert_eq!(turns, if cancelled { vec![] } else { vec![90.] });
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn unapplied_text_survives_a_crash_only_on_its_original_page(cx: &mut TestAppContext) {
    use crate::ocr::{catalog, layout, review::Choice};
    let root = crate::store::testing::scratch("review-crash");
    let disk = Disk::open(&root, cx);
    let line = layout::Line {
        block: 0,
        text: "Hello world".into(),
        left: 12.,
        right: 180.,
        baseline: 210.,
        size: 12.,
        role: None,
        heading_level: None,
        paragraph_break: None,
        table_cell: None,
    };
    let catalog::Read::Page(page) = catalog::from_evb_ocr_lines(1, &[line]) else {
        panic!("expected readable text");
    };
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", None, cx);
        let shared = seed.tab.shared.clone().unwrap();
        window::open(disk.options.clone(), vec![seed], None, cx);
        shared.update(cx, |doc, cx| {
            doc.edit_review(
                &page,
                |draft| draft.edit(0, "Hello שלום".into(), Choice::Rtl),
                cx,
            );
        });
    });
    disk.settle(cx);
    end(cx);
    disk.restore(cx);
    cx.read(|cx| {
        let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
        let doc = tabs[0].3.read(cx).shared().unwrap().read(cx);
        let draft = doc.review.applicable(&page).expect("recovered text");
        assert_eq!(draft.paragraphs[0].text, "Hello שלום");
        assert_eq!(draft.paragraphs[0].direction, Choice::Rtl);
        assert!(doc.unsaved());
        assert!(!doc.dirty(), "recovery must not apply the draft to the PDF");
        let mut other = page.clone();
        other.digest.push('x');
        assert!(doc.review.applicable(&other).is_none());
        other = page.clone();
        other.word_map = None;
        assert!(doc.review.applicable(&other).is_none());
    });
    assert_eq!(std::fs::read(root.join("Book.pdf")).unwrap(), b"%PDF-1.4\n");
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

fn review_page() -> crate::ocr::review::Page {
    crate::ocr::review::Page {
        number: 1,
        text: "Original".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "original".into(),
    }
}

fn reviewed_book(
    disk: &Disk,
    save: bool,
    cx: &mut TestAppContext,
) -> (
    WorkspaceHandle,
    Entity<SharedDocument>,
    crate::ocr::review::Page,
) {
    use crate::ocr::review::Choice;
    let page = review_page();
    let mut seed = cx.update(|cx| disk.seed("Book.pdf", None, cx));
    let shared = seed.tab.shared.clone().unwrap();
    let path = disk.root.join("Book.pdf");
    let revision = crate::engine::file_revision(&path).unwrap();
    cx.update(|cx| {
        register(&shared, cx);
        shared.update(cx, |doc, cx| {
            if save {
                // An unpublished working revision gives ordinary Save real bytes to publish.
                let candidate = disk.root.join("working.pdf");
                std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(1)).unwrap();
                let mut edits = doc.edits.clone().unwrap();
                let basis = edits.ocr_basis().unwrap();
                let notes = crate::pilot_edit::NoteDrafts::new();
                let adopted = edits
                    .adopt_ocr(&basis, &revision, &candidate, &notes, &|| false)
                    .unwrap();
                edits.ocr_adopted(adopted);
                doc.set_edits("", edits, cx);
            }
            doc.edit_review(
                &page,
                |draft| draft.edit(0, "Corrected".into(), Choice::Auto),
                cx,
            );
        });
    });
    disk.settle(cx);
    if save {
        let ticket = shared.update(cx, |doc, cx| {
            doc.begin_save(document::SaveIntent::Save, &revision, Arc::from([PAGE]), cx)
                .unwrap()
                .unwrap()
        });
        let done = ticket.run();
        shared.update(cx, |doc, cx| {
            assert_eq!(
                doc.finish_save(done, cx).unwrap(),
                crate::pilot_edit::Saved::Done
            );
        });
        disk.settle(cx);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(disk.root.join("working.pdf")).unwrap()
        );
        seed.tab.initial = Some(Ok(cx.read(|cx| {
            cx.global::<Session>()
                .readers
                .inert_pdf(shared.read(cx).view_path(), PAGE)
        })));
    }
    cx.update(|cx| window::open(disk.options.clone(), vec![seed], None, cx));
    disk.settle(cx);
    let handle = cx.read(|cx| {
        let handle = workspaces(cx)[0];
        let viewer = handle.read(cx).unwrap().agent_tabs().1[0].3.read(cx);
        assert!(!viewer.unsaved(cx), "no PDF edit remains");
        assert!(viewer.shows_unsaved(cx));
        let id = shared.read(cx).directory().unwrap();
        assert!(checkpoint::holds_unsaved_work(disk.store.root(), &id));
        handle
    });
    (handle, shared, page)
}

fn press_review_close(view: &mut VisualTestContext, button: &'static str) {
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.debug_bounds("dialog-button-2").is_none(),
        "a review-only draft must not offer PDF Save"
    );
    let bounds = view.debug_bounds(button).expect("review close button");
    view.simulate_click(bounds.center(), gpui::Modifiers::default());
    view.run_until_parked();
}

#[gpui::test]
fn a_discarded_review_does_not_reopen_after_tab_window_or_clean_quit(cx: &mut TestAppContext) {
    for (scope, save) in [
        (Scope::Tab, false),
        (Scope::Tab, true),
        (Scope::Window, false),
        (Scope::Quit, false),
    ] {
        let root = crate::store::testing::scratch(&format!("discard-review-{scope:?}-{save}"));
        let disk = Disk::open(&root, cx);
        let (handle, shared, _) = reviewed_book(&disk, save, cx);
        let original = std::fs::read(root.join("Book.pdf")).unwrap();
        let directory = cx.read(|cx| shared.read(cx).directory().unwrap());
        let mut view = VisualTestContext::from_window(handle.window(), cx);
        view.update(|window, _| window.activate_window());
        view.run_until_parked();
        match scope {
            Scope::Tab => {
                view.dispatch_action(crate::shell::commands::Close);
            }
            Scope::Window => assert!(!view.simulate_close()),
            Scope::Quit => cx.update(quit),
            Scope::UpdateRestart => unreachable!(),
        }
        press_review_close(&mut view, "dialog-button-1");
        disk.settle(cx);
        assert_eq!(cx.read(|cx| shared.read(cx).views()), 0, "{scope:?}");
        assert!(
            !checkpoint::holds_unsaved_work(disk.store.root(), &directory),
            "{scope:?}, after Save = {save}"
        );
        if scope != Scope::Tab {
            assert!(cx.read(workspaces).is_empty());
        }
        drop(shared);
        end(cx);
        disk.restore(cx);
        assert!(
            !disk
                .shown(cx)
                .iter()
                .flatten()
                .any(|(name, _)| name == "Book.pdf"),
            "{scope:?}, after Save = {save}"
        );
        assert_eq!(std::fs::read(root.join("Book.pdf")).unwrap(), original);
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn cancel_and_a_superseded_discard_keep_the_latest_review_on_disk(cx: &mut TestAppContext) {
    for changed in [false, true] {
        let root = crate::store::testing::scratch(&format!("cancel-review-{changed}"));
        let disk = Disk::open(&root, cx);
        let (handle, shared, page) = reviewed_book(&disk, false, cx);
        let mut view = VisualTestContext::from_window(handle.window(), cx);
        view.update(|window, _| window.activate_window());
        view.run_until_parked();
        view.dispatch_action(crate::shell::commands::Close);
        view.run_until_parked();
        let expected = if changed {
            // The button still names the earlier generation. It must ask again.
            shared.update(&mut view, |doc, cx| {
                doc.edit_review(
                    &page,
                    |draft| draft.edit(0, "Later".into(), crate::ocr::review::Choice::Auto),
                    cx,
                );
            });
            press_review_close(&mut view, "dialog-button-1");
            "Later"
        } else {
            "Corrected"
        };
        press_review_close(&mut view, "dialog-button-0");
        disk.settle(cx);
        assert_eq!(cx.read(|cx| shared.read(cx).views()), 1);
        drop(shared);
        end(cx);
        disk.restore(cx);
        cx.read(|cx| {
            let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
            let doc = tabs[0].3.read(cx).shared().unwrap().read(cx);
            assert_eq!(doc.review.get(&page).paragraphs[0].text, expected);
        });
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn a_surviving_pane_keeps_the_review_after_close_and_restart(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("surviving-review");
    let disk = Disk::open(&root, cx);
    let (handle, shared, page) = reviewed_book(&disk, false, cx);
    handle
        .update(cx, |workspace, window, cx| {
            workspace.choose_split_for_test(crate::workspace::layout::Direction::Right, window, cx);
        })
        .unwrap();
    disk.settle(cx);
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 2);
    let mut view = VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.dispatch_action(crate::shell::commands::Close);
    disk.settle(cx);
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 1);
    drop(shared);
    end(cx);
    disk.restore(cx);
    cx.read(|cx| {
        let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        let doc = tabs[0].3.read(cx).shared().unwrap().read(cx);
        assert_eq!(doc.review.get(&page).paragraphs[0].text, "Corrected");
    });
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_review_edit_while_the_saved_pdf_reopens_holds_update_restart(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("review-during-reopen");
    let (shared, gate) = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (shared, seed) = seed_dirty_for_restart(&root, "Book.pdf", true, cx);
        window::open(options, vec![seed], None, cx);
        (shared, cx.global::<Session>().readers.push_open_gate())
    });
    cx.run_until_parked();
    let handle = cx.read(workspaces)[0];
    let ready = Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(ready.get(), None);
    assert!(!cx.read(|cx| shared.read(cx).dirty()));
    let page = review_page();
    shared.update(cx, |doc, cx| {
        doc.edit_review(
            &page,
            |draft| draft.edit(0, "Later".into(), crate::ocr::review::Choice::Auto),
            cx,
        );
    });
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(ready.get(), Some(false));
    cx.read(|cx| {
        assert_eq!(
            shared.read(cx).review.get(&page).paragraphs[0].text,
            "Later"
        )
    });
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn linked_review_paragraphs_reopen_with_both_corrections(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("linked-review-restart");
    let root = std::fs::canonicalize(root).unwrap();
    correct_in_both_panes(&root, cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// The first draft names the file by its resolved path. The next word is still accepted, and print and
/// export still work.
#[cfg(unix)]
#[gpui::test]
fn linked_review_paragraphs_in_a_linked_folder_take_both_corrections(cx: &mut TestAppContext) {
    let base = crate::store::testing::scratch("linked-review-link");
    let (folder, link) = (base.join("folder"), base.join("link"));
    std::fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    correct_in_both_panes(&link, cx);
    std::fs::remove_dir_all(base).unwrap();
}

fn correct_in_both_panes(root: &Path, cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let disk = Disk::open(root, cx);
    let page = crate::ocr::review::Page {
        number: 1,
        text: "Helo Wold".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "reading".into(),
    };
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", None, cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    handle
        .update(cx, |workspace, window, cx| {
            workspace.choose_split_for_test(crate::workspace::layout::Direction::Right, window, cx);
        })
        .unwrap();
    disk.settle(cx);
    let fields = handle
        .update(cx, |workspace, _, cx| {
            let tabs = workspace.agent_tabs().1;
            assert_eq!(tabs.len(), 2);
            assert_ne!(tabs[0].1, tabs[1].1);
            tabs.iter()
                .map(|tab| {
                    tab.3.update(cx, |viewer, cx| {
                        viewer.first_review_field_for_test(page.clone(), cx)
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap();
    for (field, range, word) in [(&fields[0], 0..4, "Help"), (&fields[1], 5..9, "Word")] {
        handle
            .update(cx, |_, window, cx| {
                field.update(cx, |field, cx| {
                    field.replace_text_in_range(Some(range), word, window, cx)
                });
            })
            .unwrap();
        cx.run_until_parked();
    }
    disk.settle(cx);
    let original = std::fs::read(root.join("Book.pdf")).unwrap();
    cx.read(|cx| {
        for field in &fields {
            assert_eq!(field.read(cx).text(), "Help Word");
        }
        for tab in workspaces(cx)[0].read(cx).unwrap().agent_tabs().1 {
            let source = tab
                .3
                .read(cx)
                .output_source_for_test(cx)
                .expect("print and export still find the bytes on screen");
            assert_eq!(
                source.snapshot_bytes_for_test().unwrap(),
                original,
                "print and export snapshot the exact bytes shown in the pane"
            );
        }
    });
    drop(fields);
    end(cx);
    disk.restore(cx);
    cx.read(|cx| {
        let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 2);
        for tab in tabs {
            let doc = tab.3.read(cx).shared().unwrap().read(cx);
            assert_eq!(doc.review.get(&page).paragraphs[0].text, "Help Word");
            assert!(doc.unsaved());
        }
    });
    end(cx);
}

/// #3235: the reader emptied a restyled label. The style is kept through two crashes, and the label
/// alone does not make its file unsaved.
#[gpui::test]
fn an_emptied_label_keeps_its_style_through_two_crashes(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("emptied-label");
    let disk = Disk::open(&root, cx);
    let mut label = NoteDraft::new(0, PAGE, [100., 100., 300., 140.], 14.).unwrap();
    assert!(!label.worth_recovering(), "only placed");
    label.restyle_label("color", serde_json::json!("#123456"));
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(label), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    for _ in 0..2 {
        disk.settle(cx);
        assert!(!cx.read(unsaved));
        end(cx);
        disk.restore(cx);
        let label = cx.read(|cx| {
            let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
            tabs[0].3.read(cx).note_draft(cx)
        });
        let label = label.expect("the emptied label is open again");
        assert_eq!(label.text, "");
        assert_eq!(label.label_field("color").unwrap(), "#123456");
        // Else the reader's next touch would drop it from the record.
        assert!(
            label.worth_recovering(),
            "the style still counts as changed"
        );
    }
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// A clean document whose bookmark title the reader is typing over. No close asks the field.
fn typing_a_title(root: &Path, cx: &mut TestAppContext) -> Disk {
    let disk = Disk::open(root, cx);
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", None, cx);
        let shared = seed.tab.shared.clone().unwrap();
        register(&shared, cx);
        shared.update(cx, |shared, _| {
            let bookmark = serde_json::json!({"title": "Old title", "pageIndex": 0, "items": []});
            let metadata = crate::history::metadata::Metadata {
                bookmarks: Some(vec![bookmark]),
                ..Default::default()
            };
            shared.edits.as_mut().unwrap().import_metadata(metadata);
        });
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |viewer, cx| {
                viewer.type_bookmark_title("Half a new ti", window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer.read(cx).is_typing_bookmark_title()));
    disk
}

/// The system ends the app while the reader types a bookmark title.
#[gpui::test]
fn a_bookmark_title_being_typed_is_kept_when_the_system_ends_the_app(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("typed-title");
    let disk = typing_a_title(&root, cx);
    cx.update(|cx| preserve(cx).detach());
    disk.settle(cx);
    end(cx);
    let documents = root.join("store").join("documents");
    let kept = std::fs::read_dir(documents).unwrap().any(|document| {
        std::fs::read_dir(document.unwrap().path())
            .unwrap()
            .any(|file| {
                let bytes = std::fs::read(file.unwrap().path()).unwrap();
                String::from_utf8_lossy(&bytes).contains("Half a new ti")
            })
    });
    assert!(kept);
    std::fs::remove_dir_all(root).unwrap();
}

/// Windows asks to log off while the only work is a title being typed, and the profile's disk is full.
/// Preservation takes the title into the document, so the log-off waits for the reader.
#[gpui::test]
fn a_log_off_is_refused_when_a_title_being_typed_cannot_be_kept(cx: &mut TestAppContext) {
    use crate::application::shutdown::{EndSession, Preservation};
    use futures::FutureExt as _;
    let root = crate::store::testing::scratch("typed-title-full-disk");
    let disk = typing_a_title(&root, cx);
    assert!(!cx.read(unsaved), "only the open field holds work");
    let cx = std::cell::RefCell::new(cx);
    let mut reasons = Vec::new();
    let allow = EndSession::default().query(
        false,
        || cx.borrow().read(unsaved).then(|| "Unsaved".to_owned()),
        |reason| reasons.push(reason.to_owned()),
        || panic!("a refused log-off keeps its reason"),
        || {
            let mut cx = cx.borrow_mut();
            drill::on("commit", || Err(io::Error::other("the disk is full")));
            let preserved = cx.update(preserve);
            disk.settle(&mut cx);
            drill::clear();
            assert_eq!(preserved.now_or_never(), Some(false));
            Preservation::Failed
        },
        || unreachable!("the log-off is an ordinary one"),
    );
    assert!(!allow);
    assert_eq!(reasons, ["Unsaved"]);
    end(&mut cx.borrow_mut());
    std::fs::remove_dir_all(root).unwrap();
}

/// The system ends the app, which has time to keep the session.
fn system_end(disk: &Disk, cx: &mut TestAppContext) {
    let kept = cx.update(preserve);
    disk.settle(cx);
    assert_eq!(futures::FutureExt::now_or_never(kept), Some(true));
    end(cx);
}

/// A tab's name, its zoom, and whether its file opened.
type ReopenedTab = (String, Option<f64>, bool);

/// Every tab, and what the windows tell the reader.
fn reopened(cx: &TestAppContext) -> (Vec<ReopenedTab>, Vec<String>) {
    cx.read(|cx| {
        let mut tabs = Vec::new();
        let mut notices = Vec::new();
        for window in workspaces(cx) {
            let window = window.read(cx).unwrap();
            notices.extend(window.notice_texts_for_test());
            for (id, pane, _, viewer) in window.agent_tabs().1 {
                let viewer = viewer.read(cx);
                let zoom = viewer.checkpoint_tab(id, pane, cx).zoom;
                tabs.push((viewer.title(cx), zoom, viewer.opened_ok()));
            }
        }
        (tabs, notices)
    })
}

/// A session with one file at 150 %, whose next start is still reading that file.
fn restoring_a_slow_file(root: &Path, cx: &mut TestAppContext) -> Disk {
    let disk = Disk::open(root, cx);
    cx.update(|cx| {
        let seed = disk.seed("Plan.pdf", None, cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let viewer = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1[0]
            .3
            .clone();
        viewer.update(cx, |viewer, _| {
            viewer.set_view_for_test(1, crate::viewport::Zoom::Manual(1.5));
        });
    });
    system_end(&disk, cx);
    crate::viewport::SLOW_FILES.set(true);
    disk.restore(cx);
    crate::viewport::SLOW_FILES.set(false);
    let (tabs, _) = reopened(cx);
    assert_eq!(tabs, [("Plan.pdf".to_owned(), Some(1.5), false)]);
    disk
}

/// The system ends the app while the tabs of the last session are still opening. That stopped the app, not
/// the file: the next start opens it where the reader was.
#[gpui::test]
fn a_tab_still_opening_at_a_system_end_opens_at_the_next_start(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("end-while-opening");
    let disk = restoring_a_slow_file(&root, cx);
    system_end(&disk, cx);
    disk.restore(cx);
    let (tabs, notices) = reopened(cx);
    assert_eq!(tabs, [("Plan.pdf".to_owned(), Some(1.5), true)]);
    assert_eq!(notices, Vec::<String>::new());
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// A file that takes the app down with it is not opened again by itself.
#[gpui::test]
fn a_tab_still_opening_at_a_crash_is_not_opened_again(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("crash-while-opening");
    let disk = restoring_a_slow_file(&root, cx);
    end(cx);
    disk.restore(cx);
    let (tabs, notices) = reopened(cx);
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].0, "");
    assert_eq!(notices.len(), 1);
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// The first open of a file in the Start tab, cut off by the system end.
#[gpui::test]
fn a_file_first_opening_in_the_start_tab_at_a_system_end_opens_at_the_next_start(
    cx: &mut TestAppContext,
) {
    let root = crate::store::testing::scratch("end-first-open");
    let disk = Disk::open(&root, cx);
    let path = root.join("New.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        window::open(disk.options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    crate::viewport::SLOW_FILES.set(true);
    cx.update(|cx| {
        let window = workspaces(cx)[0];
        window
            .update(cx, |workspace, window, cx| {
                workspace.open_prepared(path, false, None, window, cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    crate::viewport::SLOW_FILES.set(false);
    system_end(&disk, cx);
    disk.restore(cx);
    let (tabs, notices) = reopened(cx);
    assert_eq!(tabs.len(), 1);
    assert_eq!((tabs[0].0.as_str(), tabs[0].2), ("New.pdf", true));
    assert_eq!(notices, Vec::<String>::new());
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Files the reader chose that no tab shows yet. The first takes the empty Start tab, as when it opens.
#[gpui::test]
fn files_still_being_read_at_a_system_end_open_at_the_next_start(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("end-while-reading");
    let disk = Disk::open(&root, cx);
    let files = ["First.pdf", "Photo.png", "Second.pdf"].map(|name| root.join(name));
    for file in &files {
        std::fs::write(file, b"%PDF-1.4\n").unwrap();
    }
    cx.update(|cx| {
        window::open(disk.options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| crate::application::submit(files.into(), cx));
    cx.run_until_parked();
    system_end(&disk, cx);
    disk.restore(cx);
    let (tabs, notices) = reopened(cx);
    let opened: Vec<_> = tabs.iter().map(|tab| (tab.0.as_str(), tab.2)).collect();
    assert_eq!(opened, [("First.pdf", true), ("Second.pdf", true)]);
    assert_eq!(notices, Vec::<String>::new());
    let front = cx.read(|cx| {
        let window = workspaces(cx)[0].read(cx).unwrap();
        let (active, tabs) = window.agent_tabs();
        tabs.iter().position(|tab| Some(tab.0) == active)
    });
    assert_eq!(front, Some(1), "the last one opened is in front");
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// The file that takes the app down stands behind another tab. It is not opened at every start for ever.
#[gpui::test]
fn a_file_behind_the_tab_in_front_does_not_stop_every_start(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("crash-behind");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seeds = ["Behind.pdf", "Front.pdf"].map(|name| disk.seed(name, None, cx));
        window::open(disk.options.clone(), seeds.into(), None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let window = workspaces(cx)[0];
        window
            .update(cx, |workspace, window, cx| {
                let tab = workspace.agent_tabs().1[1].0.clone();
                assert!(workspace.activate_tab(&tab, window, cx));
            })
            .unwrap();
    });
    system_end(&disk, cx);
    let mut names = Vec::new();
    for _ in 0..3 {
        crate::viewport::SLOW_FILES.set(true);
        disk.restore(cx);
        crate::viewport::SLOW_FILES.set(false);
        let (tabs, _) = reopened(cx);
        names.push(tabs.into_iter().map(|tab| tab.0).collect::<Vec<_>>());
        end(cx);
    }
    assert_eq!(names[0], ["Behind.pdf", "Front.pdf"]);
    assert_eq!(names[1], ["Behind.pdf", ""]);
    assert_eq!(names[2], ["", ""]);
    std::fs::remove_dir_all(root).unwrap();
}

/// The app stops while one tab opens and another waits for its password. Only the first can be the cause.
#[gpui::test]
fn a_tab_that_waits_for_its_password_is_not_held_back_after_a_crash(cx: &mut TestAppContext) {
    for (locked, wanted) in [(1, ["", "Front.pdf"]), (0, ["Behind.pdf", ""])] {
        let root = crate::store::testing::scratch("crash-beside-password");
        let disk = Disk::open(&root, cx);
        cx.update(|cx| {
            let seeds = ["Behind.pdf", "Front.pdf"].map(|name| disk.seed(name, None, cx));
            window::open(disk.options.clone(), seeds.into(), None, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let window = workspaces(cx)[0];
            window
                .update(cx, |workspace, window, cx| {
                    let tab = workspace.agent_tabs().1[1].0.clone();
                    assert!(workspace.activate_tab(&tab, window, cx));
                })
                .unwrap();
        });
        system_end(&disk, cx);
        crate::viewport::SLOW_FILES.set(true);
        disk.restore(cx);
        crate::viewport::SLOW_FILES.set(false);
        cx.update(|cx| {
            let window = workspaces(cx)[0];
            window
                .update(cx, |workspace, window, cx| {
                    let viewer = workspace.agent_tabs().1[locked].3.clone();
                    viewer.update(cx, |viewer, cx| {
                        let path = root.join(["Behind.pdf", "Front.pdf"][locked]);
                        viewer.show_password_for_test(path, false, window, cx);
                        cx.emit(crate::viewport::TabEvent::PasswordQuestion);
                    });
                })
                .unwrap();
        });
        disk.settle(cx);
        end(cx);
        disk.restore(cx);
        let (tabs, notices) = reopened(cx);
        let names: Vec<_> = tabs.iter().map(|tab| tab.0.as_str()).collect();
        assert_eq!(names, wanted);
        assert_eq!(notices.len(), 1);
        end(cx);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The reader takes back a quit and then the file that was opening. A crash after that does not bring the
/// file back.
#[gpui::test]
fn a_file_cancelled_after_a_quit_was_called_off_stays_closed(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("called-off");
    let disk = Disk::open(&root, cx);
    let path = root.join("Unwanted.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        window::open(disk.options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let kept = |disk: &Disk| {
        let files = disk.ledger.checkpoints.read_all().unwrap();
        files.into_iter().any(|(_, file)| {
            let stored = file.unwrap().unwrap();
            stored.workspace.tabs.iter().any(|tab| tab.has_document())
        })
    };
    cx.update(|cx| {
        crate::application::submit(vec![path], cx);
        preserve(cx).detach();
    });
    disk.settle(cx);
    assert!(kept(&disk));
    cx.update(cancel_quit);
    cx.update(crate::application::cancel);
    disk.settle(cx);
    assert!(!kept(&disk));
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// No file opens by a name that is not Unicode, and its nearest spelling can be another file.
#[cfg(unix)]
#[gpui::test]
fn a_name_that_is_not_unicode_brings_no_other_file_back(cx: &mut TestAppContext) {
    use std::os::unix::ffi::OsStrExt as _;
    let root = crate::store::testing::scratch("end-not-unicode");
    let disk = Disk::open(&root, cx);
    std::fs::write(root.join("Plan\u{fffd}.pdf"), b"%PDF-1.4\n").unwrap();
    let path = root.join(std::ffi::OsStr::from_bytes(b"Plan\xff.pdf"));
    cx.update(|cx| {
        window::open(disk.options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| crate::application::submit(vec![path], cx));
    system_end(&disk, cx);
    disk.restore(cx);
    let (tabs, _) = reopened(cx);
    assert!(tabs.iter().all(|tab| tab.0.is_empty()), "{tabs:?}");
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// #3235: the windows of a system shutdown stay usable while jobs stop. A tab chosen after the session
/// was made durable is still the one in front at the next start.
#[gpui::test]
fn a_tab_chosen_in_the_last_moment_of_a_shutdown_is_in_front_again(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("last-moment");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seeds = ["First.pdf", "Second.pdf"].map(|name| disk.seed(name, None, cx));
        window::open(disk.options.clone(), seeds.into(), None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let choose = |index: usize, cx: &mut TestAppContext| {
        handle
            .update(cx, |workspace, window, cx| {
                let tab = workspace.agent_tabs().1[index].0.clone();
                assert!(workspace.activate_tab(&tab, window, cx));
                tab
            })
            .unwrap()
    };
    // No clock passes: the system does not wait for the delay of a checkpoint. The settings are
    // written on a thread of their own.
    let written = |expected: &str, cx: &mut TestAppContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            for job in disk.jobs.try_iter() {
                disk.ledger.perform(job);
            }
            let files = disk.ledger.checkpoints.read_all().unwrap();
            let front = files.first().and_then(|(_, file)| {
                let stored = file.as_ref().unwrap().as_ref()?;
                stored.workspace.active_tab_id.clone()
            });
            if front.as_deref() == Some(expected) || std::time::Instant::now() > deadline {
                break front;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let first = choose(0, cx);
    cx.update(|cx| preserve(cx).detach());
    assert_eq!(written(&first, cx), Some(first));
    let second = choose(1, cx);
    let traced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trace = traced.clone();
    let until = std::time::Instant::now() + Duration::from_secs(60);
    cx.update(|cx| {
        let traces = move || trace.store(true, std::sync::atomic::Ordering::SeqCst);
        crate::application::shutdown::leave(
            None,
            || crate::jobs::shutdown::Reason::SystemShutdown,
            until,
            traces,
            cx,
        )
    });
    cx.run_until_parked();
    let has_traces = || traced.load(std::sync::atomic::Ordering::SeqCst);
    assert!(!has_traces(), "the session comes before the traces");
    assert_eq!(written(&second, cx), Some(second));
    cx.run_until_parked();
    assert!(has_traces());
    end(cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_failed_save_does_not_grant_a_second_unverified_copy(cx: &mut TestAppContext) {
    use crate::store::{
        ROOM,
        fsio::NO_CLONE,
        lease, manifest,
        reach::{self, drills},
    };
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    let source = root.path().join("Book.pdf");
    NO_CLONE.set(true);
    ROOM.set(Some(false));
    drill::on("whole-read", || Err(io::ErrorKind::Interrupted.into()));
    let seed = cx.update(|cx| disk.seed("Book.pdf", Some(written("Mine")), cx));
    let shared = seed.tab.shared.clone().unwrap();
    cx.run_until_parked();
    drill::clear();
    let id = cx.read(|cx| shared.read(cx).directory().unwrap());
    let dir = disk.store.root().join(manifest::DOCUMENTS_DIR).join(&id);
    let record =
        || manifest::decode_bytes(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    assert!(record().current.is_none() && record().opened_content().is_none());

    let path = root.path().join("busy.pdf");
    std::fs::write(&path, b"busy").unwrap();
    let drive = drills::Dead::in_copies(&path);
    let asked = path.clone();
    assert!(
        reach::work(std::slice::from_ref(&path), move || {
            let _lease = lease::lock_destination(&asked).unwrap();
            drills::copy(&asked);
        })
        .is_none()
    );
    assert!(lease::is_left_locked(&path));
    let ticket = shared.update(cx, |doc, cx| {
        let intent = document::SaveIntent::SaveAs {
            path: path.clone(),
            fact: None,
        };
        doc.begin_save(
            intent,
            &crate::engine::file_revision(&source).unwrap(),
            std::sync::Arc::from([PAGE]),
            cx,
        )
        .unwrap()
        .unwrap()
    });
    let done = ticket.run();
    drive.answer();
    drills::next_start(&path);
    assert!(
        cx.update(|cx| shared.update(cx, |doc, cx| doc.finish_save(done, cx)))
            .is_err()
    );
    let modified = source.metadata().unwrap().modified().unwrap();
    std::fs::write(&source, b"%PDF-1.5\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    ROOM.set(Some(true));
    disk.settle(cx);
    ROOM.set(None);
    NO_CLONE.set(false);
    assert_eq!(cx.read(|cx| shared.read(cx).directory().unwrap()), id);
    let after = record();
    assert!(
        after.current.is_none(),
        "the replacement became the working copy"
    );
    assert!(
        after.opened_content().is_none(),
        "the replacement became the opening proof"
    );
    assert!(dir.join(after.drafts.unwrap()).exists());
}

#[gpui::test]
fn a_late_copy_cannot_adopt_a_same_time_replacement(cx: &mut TestAppContext) {
    use crate::store::{ROOM, fsio::NO_CLONE, manifest};
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    NO_CLONE.set(true);
    ROOM.set(Some(false));
    let seed = cx.update(|cx| disk.seed("Book.pdf", Some(written("Mine")), cx));
    let shared = seed.tab.shared.clone().unwrap();
    cx.run_until_parked();
    let id = cx.read(|cx| shared.read(cx).directory().unwrap());
    let dir = disk.store.root().join(manifest::DOCUMENTS_DIR).join(id);
    let record =
        || manifest::decode_bytes(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    assert!(record().current.is_none());
    let known = record().opened_content().unwrap().to_owned();
    let drafts = dir.join(record().drafts.unwrap());
    let note = std::fs::read(&drafts).unwrap();
    let source = root.path().join("Book.pdf");
    let modified = source.metadata().unwrap().modified().unwrap();
    std::fs::write(&source, b"%PDF-1.5\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    ROOM.set(Some(true));
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    ROOM.set(None);
    NO_CLONE.set(false);
    let after = record();
    assert!(after.current.is_none(), "the retry adopted another book");
    assert_eq!(after.opened_content(), Some(known.as_str()));
    assert_eq!(dir.join(after.drafts.unwrap()), drafts);
    assert_eq!(std::fs::read(drafts).unwrap(), note);
    assert_eq!(
        cx.read(|cx| shared
            .read(cx)
            .note(seed.tab.tab_id.as_ref().unwrap())
            .unwrap()
            .text
            .clone()),
        "Mine"
    );
}

#[gpui::test]
fn an_open_tab_can_finish_a_copy_without_another_edit(cx: &mut TestAppContext) {
    use crate::store::{ROOM, fsio::NO_CLONE, manifest};
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    NO_CLONE.set(true);
    ROOM.set(Some(false));
    let seed = cx.update(|cx| disk.seed("Book.pdf", Some(written("Mine")), cx));
    let shared = seed.tab.shared.clone().unwrap();
    cx.run_until_parked();
    let id = cx.read(|cx| shared.read(cx).directory().unwrap());
    let dir = disk.store.root().join(manifest::DOCUMENTS_DIR).join(id);
    let record =
        || manifest::decode_bytes(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    assert!(record().current.is_none());
    ROOM.set(Some(true));
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    ROOM.set(None);
    NO_CLONE.set(false);
    let copy = record().current.expect("space returned, no further edit");
    assert_eq!(
        std::fs::read(dir.join(copy.file)).unwrap(),
        std::fs::read(root.path().join("Book.pdf")).unwrap()
    );
}

/// The disk is full while the reader edits, and then has room again. Nobody types another word.
#[cfg(unix)]
#[gpui::test]
fn protection_comes_back_by_itself_after_a_refused_draft(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("draft-retry");
    let disk = Disk::open(&root, cx);
    // A file in the place of the store's folder refuses every write, as a full disk does.
    let folder = root.join("store");
    assert!(!folder.exists(), "the first write makes it");
    std::fs::write(&folder, b"").unwrap();
    let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
    note.text = "Not protected yet".into();
    let seed = cx.update(|cx| disk.seed("Book.pdf", Some(note), cx));
    let shared = seed.tab.shared.clone().unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).recovery_failure().is_some()));

    // Still full: the notice stays.
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).recovery_failure().is_some()));

    std::fs::remove_file(&folder).unwrap();
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    cx.read(|cx| {
        let shared = shared.read(cx);
        assert!(
            shared.recovery_failure().is_none(),
            "the edits are protected"
        );
        assert!(shared.directory().is_some());
    });
    let _ = std::fs::remove_dir_all(root);
}

/// A long Save runs while the reader writes, and the disk of the profile is full. The reader is told at once,
/// not when the Save ends, and the notice goes when the words are on the disk.
#[gpui::test]
fn a_refused_write_is_told_while_the_save_still_runs(cx: &mut TestAppContext) {
    use crate::store::drill::testing;
    let root = crate::store::testing::scratch("draft-during-save");
    let disk = Disk::open(&root, cx);
    let write = |text: &str| {
        let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
        note.text = text.into();
        Some(note)
    };
    let seed = cx.update(|cx| disk.seed("Book.pdf", write("Before the Save"), cx));
    let shared = seed.tab.shared.clone().unwrap();
    let tab = seed.tab.tab_id.clone().unwrap();
    cx.run_until_parked();
    let is_refused =
        |cx: &mut TestAppContext| cx.read(|cx| shared.read(cx).recovery_failure().is_some());
    let ticket = shared.update(cx, |document, cx| {
        let choice = document::SaveIntent::SaveAs {
            path: root.join("Copy.pdf"),
            fact: None,
        };
        let revision = crate::engine::file_revision(&root.join("Book.pdf")).unwrap();
        let pages = std::sync::Arc::from([PAGE]);
        let ticket = document.begin_save(choice, &revision, pages, cx);
        ticket.unwrap().unwrap()
    });
    // The document hears of the end only below, as when the last step takes long.
    let during = ticket.during();
    let done = ticket.run();
    cx.run_until_parked();
    assert!(!is_refused(cx));

    testing::on("manifest-temp-written", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    shared.update(cx, |document, cx| {
        document.set_note(&tab, write("Later"), cx)
    });
    cx.run_until_parked();
    assert!(is_refused(cx), "the later words are only in memory");
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert!(is_refused(cx), "still full");

    testing::clear();
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert!(!is_refused(cx), "the words are on the disk");

    // Disk space returns before the window has received the failed write.
    testing::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let mut retry = shared.update(cx, |document, cx| {
        document.set_note(&tab, write("Retry unchanged"), cx);
        assert_eq!(during.write(), Some(false));
        testing::clear();
        document.flush_drafts(cx)
    });
    cx.run_until_parked();
    assert_eq!(retry.try_recv().unwrap(), Some(true));
    assert!(!is_refused(cx));

    // A write fails, but the reader has typed on, and those words arrive.
    testing::on("manifest-temp-written", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    shared.update(cx, |document, cx| {
        document.set_note(&tab, write("Typed on"), cx);
        assert_eq!(during.write(), Some(false));
        testing::clear();
        document.set_note(&tab, write("And on"), cx);
    });
    cx.run_until_parked();
    assert!(!is_refused(cx), "the newest words are on the disk");

    assert!(cx.read(|cx| shared.read(cx).saving));

    // The reader discards the note: nothing is open when the Save ends, so its record is over too.
    cx.update(|cx| shared.update(cx, |document, cx| document.set_note(&tab, None, cx)));
    cx.run_until_parked();
    cx.update(|cx| shared.update(cx, |document, cx| document.finish_save(done, cx).unwrap()));
    cx.run_until_parked();
    assert!(!is_refused(cx));
    let records: Vec<_> = std::fs::read_dir(root.join("store/documents"))
        .unwrap()
        .flat_map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap())
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("drafts-"))
        .collect();
    assert!(records.is_empty(), "{records:?}");
    let _ = std::fs::remove_dir_all(root);
}

/// Prints how long the first window waits for a document of 2 GB after a crash.
#[gpui::test]
#[ignore = "a measurement that needs 5 GB of disk"]
fn the_first_window_after_a_crash_with_a_large_file(cx: &mut TestAppContext) {
    use std::io::Write;
    let root = crate::store::testing::scratch("large-restore");
    let path = root.join("Book.pdf");
    let mut file = std::fs::File::create(&path).unwrap();
    let block: Vec<u8> = (0..1 << 20).map(|at: u32| (at % 251) as u8).collect();
    file.write_all(b"%PDF-1.4\n").unwrap();
    for _ in 0..2048 {
        file.write_all(&block).unwrap();
    }
    file.sync_all().unwrap();
    drop(file);
    // The reader opens a file some time after its last change.
    crate::store::drill::testing::let_time_pass();
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written("Mine")), cx);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);
    let files = disk.ledger.checkpoints.read_all().unwrap();
    let stored = files[0].1.clone().unwrap().unwrap();
    let id = stored.directories.values().next().unwrap().clone();
    let manifest = root.join("store/documents").join(&id).join("manifest.json");
    let touch = |minutes: u64| {
        let later = std::time::SystemTime::now() + Duration::from_secs(60 * minutes);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(later).unwrap();
    };
    let wait = |case: &str| {
        let started = std::time::Instant::now();
        let restore = claim_reading(&disk.ledger.checkpoints, &Waiting::default(), |_| {
            Box::new(|index| (index == 0).then_some(PAGE))
        })
        .unwrap();
        let took = started.elapsed().as_millis();
        let found = restore.recovered.values().next().unwrap().as_ref();
        let changed = found.unwrap().edits.changed_since_crash();
        println!("FIRST WINDOW {case}: {took} ms, changed {changed}");
    };
    let record = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap()
    };
    assert!(!record()["current"].is_null(), "the store made no copy");
    wait("with a copy, unchanged");
    touch(1);
    wait("with a copy, other time");
    // As where the disk has no room for a copy.
    let content = crate::store::witness::file_witness(&path, true)
        .unwrap()
        .unwrap();
    let content = crate::store::witness::content_fact(&content)
        .unwrap()
        .to_owned();
    let mut fields = record();
    fields.as_object_mut().unwrap().remove("current");
    fields["evbOpenedContent"] = content.into();
    std::fs::write(&manifest, serde_json::to_vec(&fields).unwrap()).unwrap();
    wait("without a copy, unchanged");
    touch(2);
    wait("without a copy, other time");
    std::fs::remove_dir_all(root).unwrap();
}

/// The drive went away in the middle of a Save, and the reader closed the document and discarded the
/// changes. Its record waits for the drive, to put the original back, but the work stays discarded, also
/// for a tab of a window that a quit keeps.
#[test]
fn discarded_work_does_not_come_back_while_or_after_the_drive_is_away() {
    use crate::store::{
        directory::{Change, DraftGuard, Init, Mutation, Name, SaveOptions},
        drill::{Forced, testing as hooks},
        fsio,
        manifest::DOCUMENTS_DIR,
    };

    let original = crate::whiteboard::build_blank_pdf(1);
    for case in 0..16 {
        let [in_window, drafted, works_on, typed] = [1, 2, 4, 8].map(|bit| case & bit != 0);
        let label = format!(
            "window {in_window}, drafts {drafted}, later work {works_on}, typed during the Save {typed}"
        );
        let scratch = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(scratch.path()).unwrap();
        let store = Store::open(&root.join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let drive = root.join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let book = drive.join("Book.pdf");
        std::fs::write(&book, &original).unwrap();
        let named = fsio::resolve_destination(&book).unwrap();
        let init = Init::Destination(&book);
        let mut doc =
            DocumentDirectory::create(&store, Name::File("Book.pdf"), None, init).unwrap();
        let id = doc.id().to_owned();
        let record = store.root().join(DOCUMENTS_DIR).join(&id);
        doc.mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
            .unwrap();
        if in_window {
            let planned = checkpoints.plan_claim().unwrap();
            assert_eq!(planned.windows[0].directories.len(), 1);
            checkpoints
                .write("window-one", &planned.windows[0])
                .unwrap();
        }
        for point in [
            "s4-exchange",
            "move-write-through",
            "move-hard-link",
            "move-exclusive-rename",
            "move-plain-rename",
        ] {
            hooks::on(point, || Err(std::io::Error::other(Forced)));
        }
        let state = doc.state();
        let (during, _) = doc.begin_meanwhile();
        if typed {
            let revision = state.current.as_ref().unwrap().id;
            during.write(&[(revision, json!({"version": 1}))]).unwrap();
        }
        let saved = doc.save(SaveOptions {
            expected: state.current.as_ref().map(|current| current.id),
            byte_revision: Some(state.byte_revision),
            ..SaveOptions::default()
        });
        hooks::clear();
        assert!(saved.is_err());
        doc.leave_meanwhile(during);
        assert!(!book.exists());
        let note = |doc: &mut DocumentDirectory| {
            let expected = doc.state().current.map(|current| current.id);
            doc.set_drafts(expected, Some(json!({"version": 1})), DraftGuard::default())
                .unwrap();
        };
        if drafted {
            note(&mut doc);
        }
        let away = root.join("away");
        std::fs::rename(&drive, &away).unwrap();
        assert!(doc.remove().is_err());

        let no_work = |restored: &Restore| {
            assert_eq!(
                restored.claim.documents(),
                usize::from(in_window),
                "{label}"
            );
            assert!(restored.recovered.is_empty(), "{label}");
            for window in &restored.claim.windows {
                assert!(window.directories.is_empty(), "{label}");
                let source = window.workspace.tabs[0].source_ref.as_deref();
                assert_eq!(source, named.to_str(), "{label}");
            }
        };
        // Each start while the drive is away.
        for _ in 0..2 {
            no_work(&claim(&checkpoints).unwrap());
            assert!(record.exists(), "{label}");
        }
        if works_on {
            // Work made after all, by a version that does not know the mark.
            note(&mut DocumentDirectory::open(&store, &id).unwrap());
            let restored = claim(&checkpoints).unwrap();
            assert_eq!(restored.claim.documents(), 1, "{label}");
            assert!(restored.recovered.contains_key(&id), "{label}");
        } else {
            std::fs::rename(&away, &drive).unwrap();
            no_work(&claim(&checkpoints).unwrap());
            assert_eq!(std::fs::read(&book).unwrap(), original, "{label}");
            assert_eq!(fsio::list(&drive).unwrap(), ["Book.pdf"], "{label}");
            assert!(!record.exists(), "{label}");
        }
    }
}

/// The notice of a quit held on a full disk: its title and its text.
fn held_on_a_full_disk(answers: Confirmations, cx: &mut TestAppContext) -> (String, String) {
    cx.update(|cx| held_now(answers, cx))
}

fn held_now(answers: Confirmations, cx: &mut App) -> (String, String) {
    cx.global_mut::<Session>().quitting = Some(Quitting {
        attempt: 7,
        answers,
        allow_unpreserved: false,
        preserving: true,
        work_written: false,
        windowless: false,
        ended: false,
    });
    quit_held(7, cx);
    let toasts = workspaces(cx)[0].read(cx).unwrap().toasts().read(cx);
    let held = toasts.item_for_test("quit-preservation-held").unwrap();
    let text = held.description.clone().unwrap();
    (held.title.to_string(), text.to_string())
}

#[gpui::test]
fn a_held_quit_warns_about_edits_only_while_they_are_not_on_the_disk(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("quit-held-edits");
    let disk = Disk::open(&root, cx);
    drill::on("manifest-temp-written", || {
        Err(io::ErrorKind::StorageFull.into())
    });
    let note = written("not on the disk");
    let (tab, document) = cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(note.clone()), cx);
        let shared = seed.tab.shared.clone().unwrap();
        register(&shared, cx);
        let held = (seed.tab.tab_id.clone().unwrap(), shared);
        window::open(disk.options.clone(), vec![seed], None, cx);
        held
    });
    disk.settle(cx);

    let (title, text) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, "Latest edits are not protected");
    assert!(
        text.contains("the app cannot save or protect your edits"),
        "{text}"
    );

    // The reader chose not to keep the note: only the tabs are left to lose.
    let mut answers = Confirmations::default();
    answers.record(&close::Changes {
        notes: vec![(tab, note)],
        ..Default::default()
    });
    let (title, _) = held_on_a_full_disk(answers, cx);
    assert_eq!(title, "The open tabs could not be recorded");

    // The note reaches the disk, the record of the window does not.
    drill::clear();
    let flushed = cx.update(|cx| document.update(cx, |document, cx| document.flush_drafts(cx)));
    cx.run_until_parked();
    assert_eq!(flushed.now_or_never(), Some(Ok(true)));
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, "The open tabs could not be recorded");
    std::fs::remove_dir_all(root).unwrap();
}

const PROTECT: &str = "Latest edits are not protected";
const TABS: &str = "The open tabs could not be recorded";

/// A window with one document, whose open note `text` is on the disk.
fn stored_note(
    disk: &Disk,
    text: &str,
    cx: &mut TestAppContext,
) -> (String, Entity<SharedDocument>) {
    let held = cx.update(|cx| {
        let seed = disk.seed("Book.pdf", Some(written(text)), cx);
        let shared = seed.tab.shared.clone().unwrap();
        register(&shared, cx);
        let tab = seed.tab.tab_id.clone().unwrap();
        window::open(disk.options.clone(), vec![seed], None, cx);
        (tab, shared)
    });
    disk.settle(cx);
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, TABS);
    held
}

/// The note goes back to what the disk holds, while the write of another text still replaces that.
#[gpui::test]
fn a_held_quit_counts_a_running_write_as_not_yet_safe(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("quit-held-writing");
    let disk = Disk::open(&root, cx);
    let (tab, document) = stored_note(&disk, "first", cx);
    let title = cx.update(|cx| {
        document.update(cx, |document, cx| {
            let first = document.note(&tab).cloned().unwrap();
            document.set_note(&tab, Some(written("second")), cx);
            document.set_note(&tab, Some(first), cx);
        });
        held_now(Confirmations::default(), cx).0
    });
    assert_eq!(title, PROTECT);
    // The corrective write is on the disk.
    cx.run_until_parked();
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, TABS);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_held_quit_counts_a_change_of_the_pages_as_not_yet_safe(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("quit-held-paging");
    let disk = Disk::open(&root, cx);
    let (_, document) = stored_note(&disk, "kept", cx);
    document.update(cx, |document, _| {
        document.edits.as_mut().unwrap().set_paging(true)
    });
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, PROTECT);
    std::fs::remove_dir_all(root).unwrap();
}

/// Places a picture, which no page can take when it is `refused`.
fn place_picture(
    document: &Entity<SharedDocument>,
    refused: bool,
    cx: &mut TestAppContext,
) -> Arc<()> {
    let mut png = io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(16, 8, image::Rgba([7, 42, 90, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let mut picture = PilotEdit::image_draft(0, PAGE, png.get_ref()).unwrap();
    if refused {
        // Only a new annotation is accepted.
        picture.revision = 1;
    }
    document.update(cx, |document, cx| {
        let lease = document.reserve_picture(document.generation, cx).unwrap();
        document.set_picture(&lease, Some(picture), cx);
        lease
    })
}

/// The title of a Quit held while a picture is being placed beside a stored note.
fn held_with_a_picture(refused: bool, cx: &mut TestAppContext) -> String {
    let root = crate::store::testing::scratch(&format!("quit-held-picture-{refused}"));
    let disk = Disk::open(&root, cx);
    let (_, document) = stored_note(&disk, "kept", cx);
    let _placing = place_picture(&document, refused, cx);
    disk.settle(cx);
    // The note is safe, but a missing picture already needs a warning before Quit.
    document.read_with(cx, |document, _| {
        assert_eq!(document.recovery_failure().is_some(), refused);
    });
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    std::fs::remove_dir_all(root).unwrap();
    title
}

/// The record is written, but without the picture: the reader must know before Quit anyway.
#[gpui::test]
fn a_held_quit_warns_about_a_picture_that_its_record_left_out(cx: &mut TestAppContext) {
    assert_eq!(held_with_a_picture(true, cx), PROTECT);
}

#[gpui::test]
fn a_held_quit_calls_a_picture_in_its_record_safe(cx: &mut TestAppContext) {
    assert_eq!(held_with_a_picture(false, cx), TABS);
}

/// The same picture, placed while a Save runs and still there when it is over.
#[gpui::test]
fn a_held_quit_warns_about_a_picture_left_out_during_a_save(cx: &mut TestAppContext) {
    use crate::workspace::document::SaveIntent;
    let root = crate::store::testing::scratch("quit-held-picture-save");
    let disk = Disk::open(&root, cx);
    let (_, document) = stored_note(&disk, "kept", cx);
    let intent = SaveIntent::SaveAs {
        path: root.join("Copy.pdf"),
        fact: None,
    };
    let save = document.update(cx, |document, cx| {
        let save = document.begin_save(intent, "", Arc::from([PAGE]), cx);
        save.unwrap().unwrap()
    });
    let _placing = place_picture(&document, true, cx);
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, PROTECT, "while the Save runs");
    let done = save.run();
    document.update(cx, |document, cx| {
        let _ = document.finish_save(done, cx);
    });
    disk.settle(cx);
    document.read_with(cx, |document, _| {
        assert!(document.recovery_failure().is_some());
    });
    let (title, _) = held_on_a_full_disk(Confirmations::default(), cx);
    assert_eq!(title, PROTECT, "after the Save");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn retry_drive_click_reopens_the_clicked_draft(cx: &mut TestAppContext) {
    retry_drive_click(cx, false);
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn retry_drive_click_reopens_both_views_of_a_draft(cx: &mut TestAppContext) {
    retry_drive_click(cx, true);
}

fn retry_drive_click(cx: &mut TestAppContext, linked: bool) {
    use crate::store::reach::{self, drills};
    let root = crate::store::testing::scratch("drive-click");
    let disk = Disk::open(&root, cx);
    let file = root.join("Far.pdf");
    std::fs::copy("tests/fixtures/print/marked-two-page.pdf", &file).unwrap();
    cx.update(|cx| {
        let far = disk.seed("Far.pdf", Some(written("On the drive")), cx);
        let mut seeds = vec![far, disk.seed("Plain.pdf", None, cx)];
        if linked {
            let mut other = disk.seed("Far.pdf", None, cx);
            other.tab.shared = seeds[0].tab.shared.clone();
            seeds.push(other);
        }
        window::open(disk.options.clone(), seeds, None, cx);
    });
    disk.settle(cx);
    end(cx);
    let mut files = std::collections::BTreeSet::from([root.join("Plain.pdf")]);
    for id in disk.store.document_ids().unwrap() {
        files.extend(disk.store.files_of(&id));
        let directory = DocumentDirectory::open(&disk.store, &id).unwrap();
        let manifest = directory.path("manifest.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        record.as_object_mut().unwrap().remove("current");
        std::fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    let drives: Vec<_> = files.iter().map(|file| drills::Dead::new(file)).collect();
    assert_eq!(reach::silent(files.clone()), files);
    disk.restore(cx);
    drop(drives);
    disk.settle(cx);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _readers: Vec<_> = cx.update(|cx| {
        let readers = cx.global::<Session>().readers.clone();
        files
            .iter()
            .map(|file| readers.inert_pdf(file.clone(), PAGE))
            .collect()
    });
    let click = |index: usize, cx: &mut TestAppContext| {
        let viewer = handle
            .update(cx, |workspace, window, cx| {
                let id = workspace.agent_tabs().1[index].0.clone();
                assert!(workspace.activate_tab(&id, window, cx));
                workspace.agent_tabs().1[index].3.clone()
            })
            .unwrap();
        disk.settle(cx);
        let waiting = cx.read(|cx| viewer.read(cx).silent_file().unwrap().to_owned());
        assert!(reach::is_known_silent(&waiting));
        let mut view = VisualTestContext::from_window(handle.window(), cx);
        view.update(|window, cx| window.draw(cx).clear(cx));
        let retry = view
            .debug_bounds("toast-action-retry-drive")
            .expect("Retry on the drive notice");
        view.simulate_click(retry.center(), gpui::Modifiers::none());
        disk.settle(cx);
        assert!(
            !reach::is_known_silent(&waiting),
            "Retry must reach the drive"
        );
        assert!(
            cx.read(|cx| viewer.read(cx).silent().is_none()),
            "the clicked tab still waits"
        );
        viewer
    };
    click(1, cx);
    let first = click(0, cx);
    assert_eq!(disk.shown(cx)[0][0].1.as_deref(), Some("On the drive"));
    if linked {
        cx.update(|cx| {
            let other = handle.read(cx).unwrap().agent_tabs().1[2].3.clone();
            let shared = first.read(cx).shared().unwrap().clone();
            assert_eq!(other.read(cx).shared(), Some(&shared));
            let id = handle.read(cx).unwrap().agent_tabs().1[0].0.clone();
            shared.update(cx, |doc, cx| {
                doc.set_note(&id, Some(written("After Retry")), cx)
            });
            assert_eq!(
                other
                    .read(cx)
                    .shared()
                    .unwrap()
                    .read(cx)
                    .note(&id)
                    .unwrap()
                    .text,
                "After Retry"
            );
        });
    }
    end(cx);
    files.iter().for_each(|file| drills::next_start(file));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_restored_split_picture_converts_once_and_keeps_one_note_history(cx: &mut TestAppContext) {
    restore_split_picture(false, cx);
}

#[gpui::test]
fn linked_extensionless_picture_retries_once_for_both_panes(cx: &mut TestAppContext) {
    restore_split_picture(true, cx);
}

fn restore_split_picture(retry: bool, cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    let source = root.path().join(if retry { "photo" } else { "photo.jpg" });
    image::RgbImage::new(16, 16)
        .save_with_format(&source, image::ImageFormat::Jpeg)
        .unwrap();
    let converted = || {
        let pdf = root.path().join("converted.pdf");
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        PilotEdit::viewed_picture(&disk.store, &source, &pdf).unwrap()
    };
    cx.update(|cx| {
        let edits = converted();
        let path = edits.working().unwrap().path.clone();
        let mut seed = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, PAGE)));
        seed.tab.shared = Some(document::recovered(
            "photo.pdf".into(),
            edits,
            Default::default(),
            cx,
        ));
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    cx.read(|cx| workspaces(cx)[0])
        .update(cx, |workspace, window, cx| {
            workspace.choose_split_for_test(crate::workspace::layout::Direction::Right, window, cx);
        })
        .unwrap();
    disk.settle(cx);
    let stored = disk.ledger.checkpoints.read_all().unwrap()[0]
        .1
        .clone()
        .unwrap()
        .unwrap();
    assert_eq!(stored.directories.len(), 2);
    assert_eq!(
        stored.directories.values().collect::<BTreeSet<_>>().len(),
        1
    );
    end(cx);
    PICTURE_REPLIES.set(Some(Vec::new()));
    disk.restore(cx);
    let mut replies = PICTURE_REPLIES.take().unwrap();
    assert_eq!(replies.len(), 1);
    if retry {
        cx.update(|cx| {
            replies.pop().unwrap()(Err(Some(Error::new("not-found", "Disconnected"))), cx)
        });
        disk.settle(cx);
        PICTURE_REPLIES.set(Some(Vec::new()));
        cx.read(|cx| workspaces(cx)[0])
            .update(cx, |workspace, window, cx| {
                let tabs = workspace.agent_tabs().1;
                assert_eq!(tabs.len(), 2);
                for tab in tabs {
                    let notice = tab
                        .3
                        .update(cx, |v, cx| v.notice(cx))
                        .expect("failed pane has Retry");
                    let retry = notice
                        .actions
                        .iter()
                        .find(|action| action.id.as_ref() == "retry-open")
                        .unwrap();
                    (retry.on_click)(window, cx);
                }
            })
            .unwrap();
        disk.settle(cx);
        replies = PICTURE_REPLIES.take().unwrap();
        assert_eq!(replies.len(), 1, "two Retry clicks share one new attempt");
    }
    let edits = converted();
    let _reader = cx.update(|cx| {
        let reader = cx
            .global::<Session>()
            .readers
            .inert_pdf(edits.working().unwrap().path.clone(), PAGE);
        replies.pop().unwrap()(Ok((edits, "photo.pdf".into())), cx);
        reader
    });
    disk.settle(cx);
    let owners = cx.read(|cx| {
        workspaces(cx)[0]
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .iter()
            .map(|tab| tab.3.read(cx).shared().unwrap().clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(owners.len(), 2);
    assert_eq!(owners[0].entity_id(), owners[1].entity_id());
    owners[0].update(cx, |doc, cx| {
        doc.set_note("first", Some(written("linked")), cx)
    });
    cx.read(|cx| {
        let doc = owners[1].read(cx);
        assert_eq!(doc.note("first").unwrap().text, "linked");
        assert_eq!(doc.save_as_name_plan(), Some((None, "photo.pdf".into())));
    });
    disk.settle(cx);
    end(cx);
}

#[gpui::test]
fn cancelling_picture_restore_answers_both_windows(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    let group = Rc::new(PictureGroup::default());
    PICTURE_REPLIES.set(Some(Vec::new()));
    cx.update(|cx| {
        for _ in 0..2 {
            let seed = Seed::of(crate::viewport::TabSeed {
                picture_open: Some(group.clone()),
                path: Some(root.path().join("scan.jpg")),
                ..Default::default()
            });
            window::open(disk.options.clone(), vec![seed], None, cx);
        }
    });
    disk.settle(cx);
    let mut replies = PICTURE_REPLIES.take().unwrap();
    assert_eq!(replies.len(), 1);
    cx.update(|cx| replies.pop().unwrap()(Err(None), cx));
    disk.settle(cx);
    cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 2);
        for handle in windows {
            let tabs = handle.read(cx).unwrap().agent_tabs().1;
            let viewer = tabs[0].3.read(cx);
            assert!(viewer.settled() && !viewer.opened_ok() && viewer.owner().is_none());
        }
    });
    end(cx);
}

#[gpui::test]
fn an_unclassified_extensionless_jpeg_is_converted_on_open(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let disk = Disk::open(root.path(), cx);
    let path = root.path().join("scan");
    image::RgbImage::new(16, 16)
        .save_with_format(&path, image::ImageFormat::Jpeg)
        .unwrap();
    PICTURE_REPLIES.set(Some(Vec::new()));
    cx.update(|cx| {
        let seed = Seed::of(crate::viewport::TabSeed {
            path: Some(path),
            ..Default::default()
        });
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    let mut replies = PICTURE_REPLIES.take().unwrap();
    assert_eq!(replies.len(), 1);
    cx.update(|cx| replies.pop().unwrap()(Err(None), cx));
    disk.settle(cx);
    end(cx);
}

#[gpui::test]
fn one_restored_tab_reopens_all_three_stored_cards_once(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("three-stored-cards");
    let disk = Disk::open(&root, cx);
    cx.update(|cx| {
        let mut seed = disk.seed("Book.pdf", Some(written("first")), cx);
        seed.tab.notes.extend([written("second"), written("third")]);
        window::open(disk.options.clone(), vec![seed], None, cx);
    });
    disk.settle(cx);
    end(cx);
    disk.restore(cx);
    cx.read(|cx| {
        let windows = workspaces(cx);
        let tabs = windows[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        let mut texts = tabs[0].3.read(cx).open_note_texts(cx);
        texts.sort();
        assert_eq!(texts, ["first", "second", "third"]);
    });
    std::fs::remove_dir_all(root).unwrap();
}
