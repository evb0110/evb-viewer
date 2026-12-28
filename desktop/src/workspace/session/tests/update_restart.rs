//! W45: the restart for an update keeps unsaved work and asks only about work that is not on disk.
use super::*;
use crate::history::metadata::{Metadata, Opening};
use crate::store::{
    directory::{Change, Init, Mutation, Name, Source},
    drill::testing as hooks,
    manifest::{DOCUMENTS_DIR, PreparedOpen},
};
use std::{cell::Cell, rc::Rc};

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

struct Profile {
    root: PathBuf,
    store: Store,
    checkpoints: Checkpoints,
}

impl Profile {
    fn new(name: &str) -> Self {
        let root = crate::store::testing::scratch(name);
        let store = Store::open(&root.join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        Self {
            root,
            store,
            checkpoints,
        }
    }

    /// The app as a start leaves it, with the queue its checkpoint writer would read.
    fn app(&self, cx: &mut App) -> (Options, mpsc::Receiver<Job>) {
        let options = test_session(cx);
        let (sender, writes) = mpsc::channel();
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(self.checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        (options, writes)
    }

    /// An open file with one unsaved edit.
    fn changed(&self, name: &str, cx: &mut App) -> (Entity<SharedDocument>, Seed) {
        let path = self.root.join(name);
        std::fs::write(&path, blank()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(self.store.clone()));
        read(&mut edits, &revision);
        open_at(&mut edits, 1);
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        register(&shared, cx);
        (shared.clone(), seed(&shared, cx))
    }

    /// A new document that was never saved.
    fn unnamed(&self, name: &str, cx: &mut App) -> (Entity<SharedDocument>, Seed) {
        let output = self.root.join("engine-output.pdf");
        std::fs::write(&output, blank()).unwrap();
        let name = self.root.join(name);
        let edits = PilotEdit::generated_in(&self.store, name.clone(), &output).unwrap();
        std::fs::remove_file(output).unwrap();
        let shared = document::recovered(name, edits, Default::default(), cx);
        (shared.clone(), seed(&shared, cx))
    }

    /// Every file of every document directory, with its bytes.
    fn stored(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.store.root().join(DOCUMENTS_DIR)];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    found.insert(path, bytes);
                }
            }
        }
        found
    }

    /// The next ordinary start, before anything has read a document.
    fn reopen(&self, cx: &mut gpui::TestAppContext) -> (mpsc::Receiver<Job>, impl Sized + use<>) {
        let restore = claim(&self.checkpoints).unwrap();
        let (writes, shown, mapped) = cx.update(|cx| {
            let (options, writes) = self.app(cx);
            // Readers the restored tabs join without the engine.
            let shown = restore
                .recovered
                .values()
                .map(|recovered| {
                    let recovered = recovered.as_ref().unwrap();
                    let working = recovered.edits.working();
                    let path = working.map_or(recovered.source.clone(), |lease| lease.path.clone());
                    cx.global::<Session>().readers.inert_pdf(path, PAGE)
                })
                .collect::<Vec<_>>();
            let mapped = restore_windows(restore, &self.checkpoints, &options, cx);
            (writes, shown, mapped)
        });
        settle(&writes, &self.checkpoints, cx);
        (writes, (shown, mapped))
    }

    /// The next ordinary start: its windows as (name, unsaved, needs a file name, protected).
    fn start(&self, cx: &mut gpui::TestAppContext) -> Vec<Vec<(String, bool, bool, bool)>> {
        let _open = self.reopen(cx);
        let mut windows = cx.read(|cx| {
            workspaces(cx)
                .iter()
                .map(|window| {
                    let window = window.read(cx).unwrap();
                    let mut tabs = window
                        .agent_tabs()
                        .1
                        .iter()
                        .map(|tab| {
                            let viewer = tab.3.read(cx);
                            let shared =
                                viewer.shared().expect("the tab has its document").read(cx);
                            (
                                shared.name().to_owned(),
                                shared.dirty(),
                                shared.requires_save_as,
                                shared.protected,
                            )
                        })
                        .collect::<Vec<_>>();
                    tabs.sort();
                    tabs
                })
                .collect::<Vec<_>>()
        });
        windows.sort();
        windows
    }
}

fn blank() -> Vec<u8> {
    crate::whiteboard::build_blank_pdf(1)
}

/// What the first read of the file finds. The unsaved work of these tests is a new opening page,
/// which a start recovers without asking the engine for page sizes.
fn read(edits: &mut PilotEdit, revision: &str) {
    edits.import(vec![], revision).unwrap();
    edits.import_metadata(Metadata {
        opening: Some(Opening(None)),
        ..Metadata::default()
    });
}

fn open_at(edits: &mut PilotEdit, page: u32) {
    let next = Metadata {
        opening: Some(Opening(Some(page))),
        ..edits.metadata().clone()
    };
    assert!(edits.set_metadata(next).unwrap());
}

fn seed(shared: &Entity<SharedDocument>, cx: &App) -> Seed {
    let shown = shared.read(cx).view_path();
    let opened = cx.global::<Session>().readers.inert_pdf(shown, PAGE);
    let mut seed = Seed::opened(Ok(opened));
    seed.tab.shared = Some(shared.clone());
    seed
}

/// One more unsaved edit, written to the store as any edit is.
fn edit(shared: &Entity<SharedDocument>, page: u32, cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        shared.update(cx, |document, cx| {
            let mut edits = document.edits.clone().unwrap();
            open_at(&mut edits, page);
            document.set_edits("", edits, cx);
        });
    });
}

fn settle(writes: &mpsc::Receiver<Job>, checkpoints: &Checkpoints, cx: &mut gpui::TestAppContext) {
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(writes, checkpoints);
    }
}

fn ask_restart(cx: &mut gpui::TestAppContext) -> Rc<Cell<Option<bool>>> {
    let ready = Rc::new(Cell::new(None));
    let answer = ready.clone();
    cx.update(|cx| begin_update_restart(move |written, _| answer.set(Some(written.is_ok())), cx));
    ready
}

#[gpui::test]
fn unsent_assistant_work_holds_restart(cx: &mut gpui::TestAppContext) {
    use crate::assistant::runtime::Assistant;
    let (_root, mut view, owner, field) = assistant_with_attachment(cx);
    cx.update(|cx| cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 1 }));
    let image = cx.read(can_restart);
    assert_eq!(cx.read(restart_hold_key), "updates.draftPending");
    view.simulate_input("Keep this");
    cx.update(|cx| {
        let panel = cx.global_mut::<Assistant>().panels.get_mut(&owner).unwrap();
        assert_eq!(panel.images.len(), 1);
        panel.images.clear();
        panel.open = false;
    });
    let hidden_text = cx.read(can_restart);
    cx.update(|cx| {
        use crate::shell::settings::PreferenceEdit;
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(false), cx);
    });
    cx.run_until_parked();
    assert!(!cx.read(can_restart));
    assert_eq!(cx.read(restart_hold_key), "updates.draftOff");
    cx.update(|cx| {
        assert_eq!(field.read(cx).text(), "Keep this");
        field.update(cx, |field, cx| field.clear_text(cx));
    });
    assert_eq!(
        [image, hidden_text, cx.read(can_restart)],
        [false, false, true]
    );
    view.update(|window, cx| {
        field.update(cx, |field, cx| field.set_text(" ", window, cx));
    });
    assert!(cx.read(can_restart), "a blank message cannot be sent");
}

#[gpui::test]
fn postponed_restart_remembers_the_attempt_across_windows(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{self, Command, StateSummary, test_support};
    use crate::assistant::runtime::Assistant;
    use crate::shell::settings::PreferenceEdit::AssistantPanelEnabled;
    let (root, mut view, owner, field) = assistant_with_attachment(cx);
    view.simulate_input("Keep this");
    let first = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        // Restart drains the preference writes made when Assistant is toggled.
        cx.set_global(Settings::load(Some(root.path())));
        Settings::set_preference(AssistantPanelEnabled(false), cx);
    });
    view.dispatch_action(crate::shell::commands::CombineFiles);
    view.run_until_parked();
    let combine = cx.read(|cx| first.read(cx).unwrap().active_viewer().unwrap().clone());
    cx.update(|cx| {
        combine.update(cx, |v, cx| {
            v.queue_combine_for_test(vec![root.path().join("document.pdf")], cx)
        });
    });
    move_shown_tab(first, cx);
    cx.update(|cx| {
        assert_eq!(workspaces(cx).len(), 2);
        let session = cx.global_mut::<Session>();
        session.settled = false;
        session.inspected = None;
    });
    let answer = Rc::new(Cell::new(None));
    let held = answer.clone();
    cx.update(|cx| begin_update_restart(move |result, _| held.set(Some(result)), cx));
    let key = answer.get().unwrap().unwrap_err();
    assert_eq!(key, "updates.draftOff");
    cx.update(|cx| {
        test_support::install_mock(
            StateSummary::Held {
                version: "0.2.2".into(),
                key,
            },
            cx,
        );
        Settings::set_preference(AssistantPanelEnabled(true), cx);
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&owner)
            .unwrap()
            .images
            .clear();
        field.update(cx, |field, cx| field.clear_text(cx));
    });
    assert_eq!(cx.read(restart_hold_key), "updates.combinePending");
    cx.update(|cx| {
        let moved = workspaces(cx).into_iter().find(|w| *w != first).unwrap();
        let list = moved.read(cx).unwrap().active_viewer().unwrap().clone();
        list.update(cx, |v, _| v.clear_combine_for_test());
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 1 });
        assert_eq!(
            update::dialog_presentation(cx).description,
            cx.global::<Settings>().active.strings.text(key)
        );
        update::perform(Command::Cancel, cx);
        assert!(matches!(
            test_support::summary(cx),
            StateSummary::Ready { .. }
        ));
        update::perform(Command::Install, cx);
        assert!(matches!(
            test_support::summary(cx),
            StateSummary::Preserving { .. }
        ));
    });
    let retry = ask_restart(cx);
    cx.run_until_parked();
    assert_eq!(retry.get(), Some(true));
}

fn dialogs(cx: &mut gpui::TestAppContext) -> usize {
    cx.read(|cx| {
        workspaces(cx)
            .iter()
            .flat_map(|window| window.read(cx).unwrap().agent_tabs().1)
            .filter(|tab| tab.3.read(cx).dialog_kind() == Some("confirm-close"))
            .count()
    })
}

/// The installer may fail or never run after the handoff: every later start is an ordinary one.
/// Each brings the same work back once, still unsaved, and leaves the files alone.
#[gpui::test]
fn the_restart_keeps_every_changed_document_without_a_question(
    cx: &mut gpui::TestAppContext,
    next: &mut gpui::TestAppContext,
    later: &mut gpui::TestAppContext,
) {
    let profile = Profile::new("w45-keeps");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let one = profile.changed("one.pdf", cx).1;
        let two = profile.changed("two.pdf", cx).1;
        let unnamed = profile.unnamed("Combined.pdf", cx).1;
        let three = profile.changed("three.pdf", cx).1;
        window::open(options.clone(), vec![one, two], None, cx);
        window::open(options, vec![unnamed, three], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(dialogs(cx), 0);
    assert_eq!(ready.get(), Some(true));
    cx.update(finish_update_restart);
    settle(&writes, &profile.checkpoints, cx);

    let file = |name: &str| (name.to_owned(), true, false, false);
    let expected = vec![
        vec![
            ("Combined.pdf".to_owned(), true, true, false),
            file("three.pdf"),
        ],
        vec![file("one.pdf"), file("two.pdf")],
    ];
    assert_eq!(profile.start(next), expected);
    assert_eq!(profile.start(later), expected);
    for name in ["one.pdf", "two.pdf", "three.pdf"] {
        assert_eq!(std::fs::read(profile.root.join(name)).unwrap(), blank());
    }
    assert!(!profile.root.join("Combined.pdf").exists());
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// The disk is full when the newest edit of one document is written. Its older draft on disk does
/// not count: only this document asks, and Don't Save removes only its drafts.
#[gpui::test]
fn only_the_document_whose_draft_was_not_written_asks(cx: &mut gpui::TestAppContext) {
    let profile = Profile::new("w45-full-disk");
    let (writes, full) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let one = profile.changed("one.pdf", cx).1;
        let unnamed = profile.unnamed("Combined.pdf", cx).1;
        let (full, full_seed) = profile.changed("full.pdf", cx);
        window::open(options.clone(), vec![one, unnamed], None, cx);
        window::open(options, vec![full_seed], None, cx);
        (writes, full)
    });
    // Everything is on disk once, as after some seconds of work.
    let first = cx.update(preserve);
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(first));
    hooks::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    edit(&full, 2, cx);
    cx.run_until_parked();

    // Without the windows' checkpoints no answer helps: refused, no question.
    let refused = Rc::new(Cell::new(None));
    let answer = refused.clone();
    cx.update(|cx| begin_update_restart(move |result, _| answer.set(Some(result)), cx));
    for _ in 0..10 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            if let Job::Barrier(done) = job {
                let _ = done.send(false);
            }
        }
    }
    assert_eq!(refused.get(), Some(Err("updates.draftNotKept")));
    assert_eq!(dialogs(cx), 0);

    let window = cx.read(|cx| workspaces(cx)[1]);
    let cancelled = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((cancelled.get(), dialogs(cx)), (None, 1));
    let before = profile.stored();
    cx.simulate_keystrokes(window.window(), "escape");
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((cancelled.get(), dialogs(cx)), (None, 0));
    assert!(cx.read(|cx| cx.global::<Session>().restarting.is_none()));
    assert!(cx.read(|cx| full.read(cx).dirty()));
    assert_eq!(profile.stored(), before, "Cancel changes nothing");

    let discarded = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(dialogs(cx), 1);
    cx.simulate_keystrokes(window.window(), "down down enter");
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((discarded.get(), dialogs(cx)), (Some(true), 0));
    let directory = cx
        .read(|cx| full.read(cx).directory())
        .expect("its older draft has a directory");
    let removed = profile.store.root().join(DOCUMENTS_DIR).join(directory);
    assert!(removed.exists(), "the exit is not certain yet");
    cx.update(finish_update_restart);
    settle(&writes, &profile.checkpoints, cx);
    hooks::clear();

    let mut kept = before;
    kept.retain(|path, _| !path.starts_with(&removed));
    assert_eq!(profile.stored(), kept);
    assert_eq!(
        std::fs::read(profile.root.join("full.pdf")).unwrap(),
        blank()
    );
    let restored = claim(&profile.checkpoints).unwrap();
    assert_eq!(
        restored.claim.documents(),
        3,
        "its tab reopens from the file"
    );
    assert_eq!(restored.recovered.len(), 2);
    drop(restored);
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// The working copy of a protected PDF is readable from its open on. The restart writes nothing
/// that the ordinary draft of the same edit has not written, and the protection comes back.
#[gpui::test]
fn the_restart_writes_no_more_of_a_decrypted_pdf_than_its_draft(
    cx: &mut gpui::TestAppContext,
    next: &mut gpui::TestAppContext,
) {
    let profile = Profile::new("w45-decrypted");
    let source = profile.root.join("locked.pdf");
    std::fs::write(&source, b"%PDF-1.7 encrypted").unwrap();
    let id = {
        let mut directory = DocumentDirectory::create(
            &profile.store,
            Name::File("locked.pdf"),
            None,
            Init::Prepared(&source, PreparedOpen::Decrypted),
        )
        .unwrap();
        directory
            .mutate(
                None,
                Mutation::new(Change::Rewrite {
                    source: Source::Bytes(&blank()),
                    imported: false,
                    open_only: true,
                    destination: None,
                }),
            )
            .unwrap();
        directory.id().to_owned()
    };
    let directory = DocumentDirectory::open(&profile.store, &id).unwrap();
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &profile.store, directory, "tab", |_| None).unwrap();
    let revision = crate::engine::file_revision(&edits.working().unwrap().path).unwrap();
    read(&mut edits, &revision);
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let shared = document::recovered(source.clone(), edits, Default::default(), cx);
        shared.update(cx, |document, _| document.protected = true);
        window::open(options, vec![seed(&shared, cx)], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);
    edit(&shared, 1, cx);
    settle(&writes, &profile.checkpoints, cx);
    let ordinary = profile.stored();

    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (Some(true), 0));
    cx.update(finish_update_restart);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(profile.stored(), ordinary);
    assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.7 encrypted");
    assert_eq!(
        profile.start(next),
        [[("locked.pdf".to_owned(), true, false, true)]]
    );
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// Settings has no place in the session record: it came back as one more Start tab each time.
#[gpui::test]
fn a_settings_tab_does_not_come_back_as_a_start_tab(
    cx: &mut gpui::TestAppContext,
    next: &mut gpui::TestAppContext,
) {
    let profile = Profile::new("w45-settings-tab");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let one = profile.changed("one.pdf", cx).1;
        window::open(options, vec![one], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);
    let window = cx.read(|cx| workspaces(cx)[0]);
    window
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::Preferences), cx);
        })
        .unwrap();
    settle(&writes, &profile.checkpoints, cx);
    cx.read(|cx| {
        let tabs = window.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 2);
        assert!(tabs[1].3.read(cx).is_settings_page());
    });

    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert_eq!(
        profile.start(next),
        [[("one.pdf".to_owned(), true, false, false)]]
    );
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// A partial sync or a restore of the profile changes the store after the last edit was written.
fn damage(folder: &Path, damage: &str) {
    let manifest = folder.join(crate::store::manifest::MANIFEST_NAME);
    let draft = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("drafts-")
        });
    let cut = |path: &Path| {
        let bytes = std::fs::read(path).unwrap();
        std::fs::write(path, &bytes[..bytes.len() / 2]).unwrap();
    };
    match damage {
        "removed draft" => std::fs::remove_file(draft.unwrap()).unwrap(),
        "truncated draft" => cut(&draft.unwrap()),
        "another draft" => std::fs::write(draft.unwrap(), "{}").unwrap(),
        "removed manifest" => std::fs::remove_file(manifest).unwrap(),
        "truncated manifest" => cut(&manifest),
        "unreadable manifest" => std::fs::write(manifest, "not JSON").unwrap(),
        other => panic!("{other}"),
    }
}

const DAMAGES: [&str; 6] = [
    "removed draft",
    "truncated draft",
    "another draft",
    "removed manifest",
    "truncated manifest",
    "unreadable manifest",
];

fn folder(
    profile: &Profile,
    shared: &Entity<SharedDocument>,
    cx: &gpui::TestAppContext,
) -> PathBuf {
    let directory = cx.read(|cx| shared.read(cx).directory()).unwrap();
    profile.store.root().join(DOCUMENTS_DIR).join(directory)
}

/// The edit counts as written, but the disk no longer holds it: it is written again, not trusted.
#[gpui::test]
fn the_restart_writes_a_draft_again_that_the_disk_lost(cx: &mut gpui::TestAppContext) {
    for (index, kind) in DAMAGES.into_iter().enumerate() {
        let profile = Profile::new(&format!("w45-lost-{index}"));
        let mut before = cx.new_app();
        let (writes, shared) = before.update(|cx| {
            let (options, writes) = profile.app(cx);
            let (shared, seed) = profile.changed("one.pdf", cx);
            window::open(options, vec![seed], None, cx);
            (writes, shared)
        });
        let first = before.update(preserve);
        settle(&writes, &profile.checkpoints, &mut before);
        assert!(futures::executor::block_on(first));
        damage(&folder(&profile, &shared, &before), kind);

        let ready = ask_restart(&mut before);
        settle(&writes, &profile.checkpoints, &mut before);
        assert_eq!(
            (ready.get(), dialogs(&mut before)),
            (Some(true), 0),
            "{kind}"
        );
        before.update(finish_update_restart);
        settle(&writes, &profile.checkpoints, &mut before);
        assert_eq!(
            profile.start(&mut cx.new_app()),
            [[("one.pdf".to_owned(), true, false, false)]],
            "{kind}"
        );
        std::fs::remove_dir_all(&profile.root).unwrap();
    }
}

/// Bytes that only the disk held cannot be written again: the window stays and asks, also where a backup
/// put back a file of the same length and time.
#[gpui::test]
fn the_restart_asks_when_the_lost_work_cannot_be_written_again(cx: &mut gpui::TestAppContext) {
    let kinds = ["untouched", "cut short", "other bytes", "unreadable"];
    for (index, kind) in kinds.into_iter().enumerate() {
        if kind == "unreadable" && !cfg!(unix) {
            continue;
        }
        let profile = Profile::new(&format!("w45-lost-copy-{index}"));
        let mut before = cx.new_app();
        let (writes, shared) = before.update(|cx| {
            let (options, writes) = profile.app(cx);
            let (shared, seed) = profile.unnamed("Combined.pdf", cx);
            window::open(options, vec![seed], None, cx);
            (writes, shared)
        });
        settle(&writes, &profile.checkpoints, &mut before);
        let copy = before.read(|cx| shared.read(cx).view_path());
        let bytes = std::fs::read(&copy).unwrap();
        let written = std::fs::metadata(&copy).unwrap().modified().unwrap();
        // A volume's clock moves in steps.
        std::thread::sleep(std::time::Duration::from_millis(50));
        match kind {
            "cut short" => std::fs::write(&copy, &bytes[..bytes.len() / 2]).unwrap(),
            "other bytes" => {
                std::fs::write(&copy, vec![b' '; bytes.len()]).unwrap();
                let file = std::fs::File::options().write(true).open(&copy).unwrap();
                file.set_modified(written).unwrap();
            }
            #[cfg(unix)]
            "unreadable" => {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&copy, PermissionsExt::from_mode(0o0)).unwrap();
            }
            _ => {}
        }

        let ready = ask_restart(&mut before);
        settle(&writes, &profile.checkpoints, &mut before);
        let expected = if kind == "untouched" {
            (Some(true), 0)
        } else {
            (None, 1)
        };
        assert_eq!((ready.get(), dialogs(&mut before)), expected, "{kind}");
        std::fs::remove_dir_all(profile.root).unwrap();
    }
}

/// On a disk that cannot clone and has no room for a copy, the drafts lie on the person's own file. On other bytes they are not
/// the work that was done.
#[gpui::test]
fn the_restart_asks_when_the_file_under_the_drafts_changed(cx: &mut gpui::TestAppContext) {
    crate::store::fsio::NO_CLONE.set(true);
    crate::store::ROOM.set(Some(false));
    let kinds = [
        "untouched",
        "changed",
        "same length and time",
        "removed",
        "folder",
    ];
    for (index, kind) in kinds.into_iter().enumerate() {
        let profile = Profile::new(&format!("w45-outside-{index}"));
        let mut before = cx.new_app();
        let writes = before.update(|cx| {
            let (options, writes) = profile.app(cx);
            let seed = profile.changed("one.pdf", cx).1;
            window::open(options, vec![seed], None, cx);
            writes
        });
        let first = before.update(preserve);
        settle(&writes, &profile.checkpoints, &mut before);
        assert!(futures::executor::block_on(first));

        let path = profile.root.join("one.pdf");
        if kind == "changed" {
            let mut bytes = std::fs::read(&path).unwrap();
            bytes.extend_from_slice(b"\n% another program\n");
            std::fs::write(&path, bytes).unwrap();
        } else if kind == "same length and time" {
            // As a sync program or a backup puts back another version.
            let mut bytes = std::fs::read(&path).unwrap();
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            *bytes.last_mut().unwrap() ^= 1;
            std::fs::write(&path, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(written).unwrap();
        } else if kind != "untouched" {
            std::fs::remove_file(&path).unwrap();
        }
        if kind == "folder" {
            std::fs::create_dir(&path).unwrap();
        }
        let ready = ask_restart(&mut before);
        settle(&writes, &profile.checkpoints, &mut before);
        let expected = if kind == "untouched" {
            (Some(true), 0)
        } else {
            (None, 1)
        };
        assert_eq!((ready.get(), dialogs(&mut before)), expected, "{kind}");
        std::fs::remove_dir_all(&profile.root).unwrap();
    }
    crate::store::fsio::NO_CLONE.set(false);
    crate::store::ROOM.set(None);
}

/// With a private copy the drafts do not need the person's file, whatever happened to it.
#[gpui::test]
fn the_restart_keeps_work_on_a_private_copy_when_the_file_changed(cx: &mut gpui::TestAppContext) {
    crate::store::ROOM.set(Some(true));
    let profile = Profile::new("w45-outside-copy");
    let path = profile.root.join("one.pdf");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    let first = cx.update(preserve);
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(first));
    cx.read(|cx| shared.read(cx).edits.clone().unwrap())
        .keep_copy(&mut Default::default());

    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(b"\n% another program\n");
    std::fs::write(&path, bytes).unwrap();
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (Some(true), 0));
    crate::store::ROOM.set(None);
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// A document that came back from a crash and was not read yet can only be read back.
#[gpui::test]
fn the_restart_reads_back_a_recovered_draft_that_nobody_changed(cx: &mut gpui::TestAppContext) {
    for (index, kind) in [None].into_iter().chain(DAMAGES.map(Some)).enumerate() {
        let profile = Profile::new(&format!("w45-recovered-{index}"));
        let mut before = cx.new_app();
        let writes = before.update(|cx| {
            let (options, writes) = profile.app(cx);
            let seed = profile.changed("one.pdf", cx).1;
            window::open(options, vec![seed], None, cx);
            writes
        });
        let first = before.update(preserve);
        settle(&writes, &profile.checkpoints, &mut before);
        assert!(futures::executor::block_on(first));

        let mut next = cx.new_app();
        let (writes, _open) = profile.reopen(&mut next);
        let shared = next.update(|cx| documents(cx).next().unwrap());
        if let Some(kind) = kind {
            damage(&folder(&profile, &shared, &next), kind);
        }
        let ready = ask_restart(&mut next);
        settle(&writes, &profile.checkpoints, &mut next);
        let expected = if kind.is_none() {
            (Some(true), 0)
        } else {
            (None, 1)
        };
        assert_eq!((ready.get(), dialogs(&mut next)), expected, "{kind:?}");
        std::fs::remove_dir_all(&profile.root).unwrap();
    }
}

/// The record holds a picture being placed as an image already on its page. One that cannot be
/// accepted there would be missing at the next start, though the record itself is on disk.
#[gpui::test]
fn the_restart_asks_when_a_picture_being_placed_cannot_be_kept(cx: &mut gpui::TestAppContext) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(16, 8, image::Rgba([7, 42, 90, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    for refused in [false, true] {
        let profile = Profile::new(&format!("w45-picture-{refused}"));
        let mut before = cx.new_app();
        let (writes, _placing) = before.update(|cx| {
            let (options, writes) = profile.app(cx);
            let (shared, seed) = profile.changed("one.pdf", cx);
            window::open(options, vec![seed], None, cx);
            let mut picture = PilotEdit::image_draft(0, PAGE, png.get_ref()).unwrap();
            if refused {
                // Only a new annotation is accepted.
                picture.revision = 1;
            }
            let placing = shared.update(cx, |document, cx| {
                let lease = document.reserve_picture(document.generation, cx).unwrap();
                document.set_picture(&lease, Some(picture), cx);
                lease
            });
            (writes, placing)
        });
        settle(&writes, &profile.checkpoints, &mut before);

        let ready = ask_restart(&mut before);
        settle(&writes, &profile.checkpoints, &mut before);
        let expected = if refused { (None, 1) } else { (Some(true), 0) };
        assert_eq!(
            (ready.get(), dialogs(&mut before)),
            expected,
            "refused: {refused}"
        );
        std::fs::remove_dir_all(&profile.root).unwrap();
    }
}

/// Proof (1): during Next -> EVB Viewer handover (`StateSummary::Rechecking`),
/// once preservation has settled and the successor has started from that
/// snapshot, Next must not accept further edits (otherwise the accepted edit
/// never reaches the successor and is lost).
#[gpui::test]
fn prove_next_edit_during_rechecking_is_not_admitted(cx: &mut gpui::TestAppContext) {
    let profile = Profile::new("w45-prove-next-rechecking");
    let mut next_app = cx.new_app();
    let (writes, shared) = next_app.update(|cx| {
        let (options, writes) = profile.app(cx);
        crate::application::update::test_support::install_mock(
            crate::application::update::StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, &mut next_app);

    let ready = ask_restart(&mut next_app);
    settle(&writes, &profile.checkpoints, &mut next_app);
    assert_eq!(ready.get(), Some(true), "preservation settles cleanly");

    // Recheck starts and launches the successor, which opens the preserved snapshot.
    next_app.update(|cx| {
        crate::application::update::test_support::set_state(
            crate::application::update::StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
    });
    let revision = crate::engine::file_revision(&profile.root.join("one.pdf")).unwrap();
    let mut successor_edits = claim(&profile.checkpoints)
        .unwrap()
        .recovered
        .into_values()
        .next()
        .unwrap()
        .unwrap()
        .edits;
    read(&mut successor_edits, &revision);
    assert_eq!(successor_edits.metadata().opening, Some(Opening(Some(1))));

    // While Next is still in Rechecking after the successor started, an edit arrives.
    edit(&shared, 2, &mut next_app);
    let next_opening =
        next_app.read(|cx| shared.read(cx).edits.as_ref().unwrap().metadata().opening);
    assert_eq!(
        next_opening,
        Some(Opening(Some(1))),
        "Next must refuse edits during Rechecking; otherwise the edit to page 2 is accepted in Next while the successor already opened page 1"
    );
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Proof (2): during Stable `Rechecking` (between `finish_preservation` and
/// `Event::Exit`, e.g. while an administrator password is asked), edits must be
/// refused so an edit cannot slip past `prove_drafts` and be lost when draft
/// persistence fails (since `shutdown::relaunch` exits with `allow_unpreserved = true`).
#[gpui::test]
fn prove_stable_edit_between_preservation_and_exit(cx: &mut gpui::TestAppContext) {
    let profile = Profile::new("w45-prove-stable-unwritable");
    let mut before = cx.new_app();
    let (writes, shared) = before.update(|cx| {
        let (options, writes) = profile.app(cx);
        crate::application::update::test_support::install_mock(
            crate::application::update::StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, &mut before);

    let ready = ask_restart(&mut before);
    settle(&writes, &profile.checkpoints, &mut before);
    assert_eq!(ready.get(), Some(true));

    before.update(|cx| {
        crate::application::update::test_support::set_state(
            crate::application::update::StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
    });

    // Break draft writes after preservation already passed, then try to edit during Rechecking.
    hooks::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    edit(&shared, 2, &mut before);
    let in_memory = before.read(|cx| shared.read(cx).edits.as_ref().unwrap().metadata().opening);
    before.update(finish_update_restart);
    let preserved = before.update(preserve);
    settle(&writes, &profile.checkpoints, &mut before);
    let _ = futures::executor::block_on(preserved);
    hooks::clear();

    let revision = crate::engine::file_revision(&profile.root.join("one.pdf")).unwrap();
    let mut recovered_edits = claim(&profile.checkpoints)
        .unwrap()
        .recovered
        .into_values()
        .next()
        .unwrap()
        .unwrap()
        .edits;
    read(&mut recovered_edits, &revision);
    assert_eq!(in_memory, Some(Opening(Some(1))));
    assert_eq!(recovered_edits.metadata().opening, Some(Opening(Some(1))));
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Sealing during `Rechecking` and `Exiting` refuses document, page, review, and
/// scan mutations; leaving `Rechecking` (failed launch, cancelled password prompt,
/// or 60s timeout) reopens editing immediately; `Held` and `Preserving` stay
/// unsealed so saving behaves as on `main`.
#[gpui::test]
fn seal_covers_all_edit_owners_reopens_on_every_exit_and_keeps_held_unsealed(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};

    let profile = Profile::new("w45-seal-owners-reopen");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);

    // Opposite harm: Held and Preserving must NOT be sealed.
    for unsealed in [
        StateSummary::Preserving {
            version: "0.2.1".into(),
        },
        StateSummary::Held {
            version: "0.2.1".into(),
            key: "updates.restartHeldDescription",
        },
    ] {
        cx.update(|cx| test_support::set_state(unsealed.clone(), cx));
        assert!(
            !cx.read(sealed),
            "{unsealed:?} must stay unsealed so Held/Preserving saving works as on main"
        );
    }

    // Both Rechecking and Exiting seal all edit owners.
    let review_page = crate::ocr::review::Page {
        number: 1,
        text: "hello".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "d1".into(),
    };
    for sealed_state in [
        StateSummary::Rechecking {
            version: "0.2.1".into(),
        },
        StateSummary::Exiting {
            version: "0.2.1".into(),
        },
    ] {
        cx.update(|cx| test_support::set_state(sealed_state.clone(), cx));
        assert!(cx.read(sealed), "{sealed_state:?} must be sealed");

        let (set_ok, pages_err, scan_ok, scan_step_ok, review_ok) = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let mut next = doc.edits.clone().unwrap();
                open_at(&mut next, 2);
                let set_ok = doc.set_edits("", next, cx);
                let generation = doc.generation;
                let pages_err = doc
                    .run_pages(
                        crate::pilot_edit::PageOp::Rotate {
                            pages: vec![0],
                            angle: 90,
                        },
                        std::sync::Arc::from([PAGE]),
                        generation,
                        false,
                        cx,
                    )
                    .err()
                    .map(|e| e.message);
                let scan_ok = doc.edit_scan(1, |opts| opts.crop = !opts.crop, cx);
                let scan_step_ok = doc.step_scan(1, false, cx);
                let page_arc = std::sync::Arc::new(review_page.clone());
                let base = std::sync::Arc::new(crate::ocr::review::Draft::new(&page_arc));
                let review_ok = doc.edit_review_shared(&page_arc, &base, |_| {}, cx);
                (set_ok, pages_err, scan_ok, scan_step_ok, review_ok)
            })
        });
        assert!(!set_ok, "{sealed_state:?}: set_edits must be refused");
        assert_eq!(
            pages_err.as_deref(),
            Some("updates.restartingStatus"),
            "{sealed_state:?}: run_pages must return restarting notice"
        );
        assert!(!scan_ok, "{sealed_state:?}: edit_scan must be refused");
        assert!(!scan_step_ok, "{sealed_state:?}: step_scan must be refused");
        assert!(
            !review_ok,
            "{sealed_state:?}: edit_review_shared must be refused"
        );
    }

    // Never stay sealed after failed launch, cancelled password question, or 60s timeout.
    for (label, next_state, next_page) in [
        (
            "failed launch",
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            2,
        ),
        (
            "cancelled password prompt",
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            3,
        ),
        ("60s handover timeout", StateSummary::Idle, 4),
    ] {
        cx.update(|cx| {
            test_support::set_state(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });
        assert!(cx.read(sealed));
        cx.update(|cx| {
            clear_update_restart(cx);
            test_support::set_state(next_state, cx);
        });
        assert!(!cx.read(sealed), "{label}: seal must reopen");
        edit(&shared, next_page, cx);
        let opening = cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().metadata().opening);
        assert_eq!(
            opening,
            Some(Opening(Some(next_page))),
            "{label}: editing must work again"
        );
        let scan_edited = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.edit_scan(1, |opts| opts.crop = !opts.crop, cx)
            })
        });
        assert!(scan_edited, "{label}: scan editing must work again");
    }

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// The window-wide handover cover intercepts clicks, keys, menu commands, file drops, and wheel
/// scroll while `update::sealed(cx)` is true, refuses system file activations once sealed, and
/// disappears with focus restored on every exit from `Rechecking`.
#[gpui::test]
fn update_restart_cover_blocks_all_window_input_restores_focus_and_clears_on_every_exit(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use crate::shell::commands;

    let profile = Profile::new("w45-seal-cover");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (shared, _) = profile.changed("one.pdf", cx);
        let shown = shared.read(cx).view_path();
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(shown, vec![PAGE; 3]);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let (pane, viewer) = cx.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        (tabs[0].1.clone(), tabs[0].3.clone())
    });
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let viewer_focus = view.read(|cx| viewer.read(cx).focus_handle(cx));
    view.update(|window, cx| {
        window.activate_window();
        window.focus(&viewer_focus, cx);
        window.draw(cx).clear(cx);
    });
    assert!(
        view.debug_bounds("update-restart-cover").is_none(),
        "cover must be absent before sealing"
    );
    let new_tab_bounds = view
        .debug_bounds(Box::leak(format!("new-tab-{pane}").into_boxed_str()))
        .expect("new-tab button bounds");
    let place_before = view.read(|cx| viewer.read(cx).place_for_test());

    // Seal the window and draw the cover.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.read(sealed));
    let cover_bounds = view
        .debug_bounds("update-restart-cover")
        .expect("window-wide cover must mount while sealed");
    assert!(
        view.debug_bounds("dialog-surface").is_some(),
        "cover must use existing ui::Dialog modal surface"
    );

    // Click under the cover: clicking New Tab changes nothing.
    view.simulate_click(new_tab_bounds.center(), gpui::Modifiers::none());
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| handle.read(cx).unwrap().agent_tabs().1.len()),
        1,
        "click under cover must not open a tab"
    );

    // Keys under the cover: navigation/shortcut keys change nothing.
    view.simulate_keystrokes("down cmd-n");
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| handle.read(cx).unwrap().agent_tabs().1.len()),
        1,
        "keys under cover must not open a tab"
    );

    // Minimize stays allowed while sealed; window-only editing/layout actions are unbound.
    view.update(|window, cx| {
        assert!(
            window.is_action_available(&commands::Minimize, cx),
            "Minimize must stay available while sealed"
        );
        assert!(
            !window.is_action_available(&crate::workspace::actions::SplitRight, cx),
            "SplitRight must be unbound while sealed"
        );
        assert!(
            !window.is_action_available(&commands::ZoomWindow, cx),
            "ZoomWindow must be unbound while sealed"
        );
    });

    // Menu commands under the cover: workspace & reader actions change nothing.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::workspace::actions::NewTab), cx);
        window.dispatch_action(Box::new(commands::Save), cx);
        window.dispatch_action(Box::new(commands::SetOpeningPage), cx);
        window.dispatch_action(Box::new(crate::field::Undo), cx);
    });
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| handle.read(cx).unwrap().agent_tabs().1.len()),
        1,
        "menu commands under cover must not open tabs"
    );
    assert_eq!(
        view.read(|cx| shared.read(cx).edits.as_ref().unwrap().metadata().opening),
        Some(Opening(Some(1))),
        "menu commands under cover must not mutate edits"
    );

    // File drop under the cover changes nothing.
    let dropped = profile.root.join("dropped.pdf");
    std::fs::write(&dropped, blank()).unwrap();
    let mut paths = gpui::ExternalPaths(Default::default());
    paths.0.push(dropped.clone());
    view.simulate_event(gpui::FileDropEvent::Entered {
        position: cover_bounds.center(),
        paths,
    });
    view.simulate_event(gpui::FileDropEvent::Submit {
        position: cover_bounds.center(),
    });
    assert!(
        view.update(|_, cx| crate::application::queued_for_test(cx))
            .is_empty(),
        "file drop under cover must not queue files"
    );

    // Scroll wheel under the cover changes nothing.
    view.simulate_event(gpui::ScrollEvent {
        position: cover_bounds.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-320.))),
        ..Default::default()
    });
    view.run_until_parked();
    let place_after = view.read(|cx| viewer.read(cx).place_for_test());
    assert_eq!(
        place_after, place_before,
        "wheel under cover must not scroll"
    );

    // External/system file activation once the install can no longer be cancelled (Exiting)
    // is not queued for the departing app.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Exiting {
                version: "0.2.1".into(),
            },
            cx,
        );
        crate::application::submit(vec![dropped.clone()], cx);
    });
    assert!(
        view.read(crate::application::queued_for_test).is_empty(),
        "system file activation once non-cancellable must not queue files"
    );

    // Cover disappears and focus returns to where it was on every exit from Rechecking.
    for (label, exit_state) in [
        (
            "password cancelled",
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
        ),
        (
            "refused check",
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
        ),
        (
            "failed successor",
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
        ),
        ("60s time limit", StateSummary::Idle),
    ] {
        gpui::TestAppContext::update(&view, |cx| {
            test_support::set_state(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
            seal_for_update_restart(cx);
        });
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.debug_bounds("update-restart-cover").is_some(),
            "{label}: cover must appear while Rechecking"
        );
        gpui::TestAppContext::update(&view, |cx| {
            clear_update_restart(cx);
            test_support::set_state(exit_state, cx);
        });
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.debug_bounds("update-restart-cover").is_none(),
            "{label}: cover must disappear once seal opens"
        );
        let restored = view.update(|window, _| viewer_focus.is_focused(window));
        assert!(restored, "{label}: focus must return to where it was");
    }

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Active Japanese IME preedit composition in a document-editing field holds update preservation,
/// is never dropped by rendering, and survives a started and then cancelled restart untouched.
#[gpui::test]
fn japanese_composition_holds_restart_and_survives_cancel(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use gpui::{EntityInputHandler as _, Focusable as _};

    let profile = Profile::new("w45-seal-japanese-ime");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (_, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    let review_page = crate::ocr::review::Page {
        number: 1,
        text: "Original".into(),
        incomplete: false,
        layout: None,
        word_map: None,
        digest: "d-ime".into(),
    };
    let field = view.update(|window, cx| {
        let field = viewer.update(cx, |viewer, cx| {
            viewer.first_review_field_for_test(review_page, cx)
        });
        window.activate_window();
        window.focus(&field.focus_handle(cx), cx);
        field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(Some(0..8), "にほんご", Some(0..4), window, cx);
        });
        field
    });

    view.read(|cx| {
        assert!(field.read(cx).is_composing());
        assert_eq!(field.read(cx).text(), "にほんご");
    });
    assert!(gpui::TestAppContext::update(&view, is_changing));

    // Start a restart while Japanese preedit is active: preservation must hold, seal must not
    // close, and rendering must never discard the composition.
    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();
    assert_eq!(
        ready.get(),
        Some(false),
        "active Japanese composition must hold update preservation"
    );
    assert!(!view.read(sealed));
    view.update(|window, cx| {
        let marked = field.update(cx, |f, cx| f.marked_text_range(window, cx));
        assert!(
            marked.is_some(),
            "rendering during started restart must not drop IME composition"
        );
        assert_eq!(field.read(cx).text(), "にほんご");
    });

    // Cancel the restart and draw again: the Japanese preedit survives intact.
    gpui::TestAppContext::update(&view, |cx| {
        clear_update_restart(cx);
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
    });
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let marked = field.update(cx, |f, cx| f.marked_text_range(window, cx));
        assert!(marked.is_some(), "Japanese composition must survive cancel");
        assert_eq!(field.read(cx).text(), "にほんご");
        assert!(field.read(cx).is_composing());
    });

    // Once the user commits the composition, preservation can proceed cleanly.
    view.update(|window, cx| {
        field.update(cx, |f, cx| f.unmark_text(window, cx));
    });
    assert!(!gpui::TestAppContext::update(&view, is_changing));

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// While an update handoff is still cancellable (`Rechecking`), the cover shows the existing
/// Cancel button reachable by pointer and keyboard (Enter, Space, Escape); cancelling opens the
/// seal, restores focus, keeps any note draft whole, and lets typing resume. Once non-cancellable
/// (`Exiting`), the button disappears and neither Escape/Enter/Space nor clicks cancel it.
/// Menu Quit while cancellable cancels the install and starts Quit as on main.
#[gpui::test]
fn cover_cancel_by_pointer_and_keys_non_cancellable_and_menu_quit(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use crate::pilot_edit::NoteDraft;
    use crate::workspace::actions::Quit;

    let profile = Profile::new("w45-seal-cover-cancel-quit");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (_, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    // Open a note draft and type into it so focus is inside the draft field.
    view.update(|window, cx| {
        window.activate_window();
        let mut note = NoteDraft::sticky(0, PAGE, [40., 120.], "#ffd400").unwrap();
        note.text = "Draft".into();
        viewer.update(cx, |viewer, cx| {
            viewer.edit_draft_for_test(note, window, cx)
        });
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    // Bare Space and Enter must NOT cancel while the Cancel button is not focused,
    // so typing on cannot accidentally cancel the restart.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes("space enter");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.read(sealed),
        "Space and Enter before Tab must not cancel the restart"
    );
    assert!(
        view.debug_bounds("update-restart-cover").is_some(),
        "cover must stay up after bare Space/Enter"
    );
    // Clean up for the per-method cancel loop below.
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        !view.read(sealed),
        "Escape must cancel immediately without Tab"
    );

    // Pointer click, Escape immediately, and Tab+Enter / Tab+Space all cancel through the
    // cover, restore focus to the draft, keep its text whole, and allow typing again.
    for (how, suffix) in [
        ("click", "1"),
        ("tab enter", "2"),
        ("tab space", "3"),
        ("escape", "4"),
    ] {
        gpui::TestAppContext::update(&view, |cx| {
            test_support::set_state(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
            seal_for_update_restart(cx);
        });
        view.update(|window, cx| window.draw(cx).clear(cx));
        let cancel_btn = view
            .debug_bounds("dialog-button-0")
            .expect("cancellable cover must show Cancel button");
        match how {
            "click" => view.simulate_click(cancel_btn.center(), gpui::Modifiers::none()),
            key => view.simulate_keystrokes(key),
        }
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            !view.read(sealed),
            "{how}: Cancel through cover must open seal"
        );
        assert!(
            view.debug_bounds("update-restart-cover").is_none(),
            "{how}: cover must disappear after Cancel"
        );
        view.simulate_input(suffix);
        view.run_until_parked();
        let text = view.read(|cx| viewer.read(cx).note_draft(cx).unwrap().text);
        assert!(
            text.ends_with(suffix),
            "{how}: typing must work again into the intact draft, got {text:?}"
        );
    }
    assert_eq!(
        view.read(|cx| viewer.read(cx).note_draft(cx).unwrap().text),
        "Draft1234",
        "draft must remain completely intact across every cancel"
    );

    // Non-cancellable handoff (Exiting): no Cancel button, keys and clicks do nothing, and Quit
    // does not start a competing quit flow.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Exiting {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let cover = view
        .debug_bounds("update-restart-cover")
        .expect("cover must show during Exiting");
    assert!(
        view.debug_bounds("dialog-button-0").is_none(),
        "non-cancellable cover must have no Cancel button"
    );
    view.simulate_keystrokes("escape enter space");
    view.simulate_click(cover.center(), gpui::Modifiers::none());
    gpui::TestAppContext::update(&view, |cx| cx.dispatch_action(&Quit));
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.read(sealed), "non-cancellable cover must stay sealed");
    assert!(
        view.debug_bounds("update-restart-cover").is_some(),
        "non-cancellable cover must stay visible"
    );
    assert!(
        !view.read(is_quitting),
        "Quit while non-cancellable must not start a competing quit flow"
    );

    // Menu Quit while cancellable (`Rechecking`) cancels the install and starts Quit as on main.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.read(sealed));
    gpui::TestAppContext::update(&view, |cx| cx.dispatch_action(&Quit));
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        !view.read(sealed),
        "menu Quit while cancellable must cancel the install and open seal"
    );
    assert!(
        view.debug_bounds("update-restart-cover").is_none(),
        "cover must disappear when Quit cancels the install"
    );
    assert!(
        view.read(is_quitting),
        "menu Quit while cancellable must proceed to quit as on main"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Real preservation completing while a freehand stroke is held must hold the
/// restart and keep the stroke intact instead of dropping it; once the pen lifts,
/// a new restart succeeds and preserves the stroke.
#[gpui::test]
fn preservation_completing_during_held_stroke_holds_restart_and_keeps_stroke(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use crate::viewport::RestartState;

    let profile = Profile::new("w45-seal-held-stroke");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    // Start real preservation (waiting on checkpoint write), then begin a stroke
    // before preservation settles.
    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    assert_eq!(
        ready.get(),
        None,
        "preservation must still be in flight before writes drain"
    );

    view.update(|_, cx| {
        let started = viewer.update(cx, |v, cx| v.begin_stroke_for_test(cx));
        assert!(started, "freehand stroke must start on the placed page");
    });
    assert!(view.read(|cx| viewer.read(cx).has_active_stroke_for_test()));

    // Let preservation finish while the stroke is still held.
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(false),
        "preservation completing during a held stroke must hold the restart"
    );
    assert!(!view.read(sealed));
    assert!(
        view.read(|cx| viewer.read(cx).has_active_stroke_for_test()),
        "held stroke must stay intact when preservation holds"
    );
    assert_eq!(
        view.read(|cx| viewer.read(cx).restart_state(cx)),
        RestartState::Busy,
        "held stroke must report Busy in restart_state"
    );

    // Lift the pen to finish the stroke, then start a new restart.
    view.update(|_, cx| {
        assert!(viewer.update(cx, |v, cx| v.end_stroke_for_test(cx)));
    });
    assert!(!view.read(|cx| viewer.read(cx).has_active_stroke_for_test()));
    assert_eq!(
        view.read(|cx| shared.read(cx).edits.as_ref().unwrap().live().count()),
        1,
        "lifting the pen must commit the stroke"
    );

    let ready2 = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready2.get(),
        Some(true),
        "a new restart must succeed once the pen lifts"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Active IME composition in a Scan Cleanup number field (such as document top
/// margin) must hold update preservation and stay intact, and preservation must
/// succeed once the composition commits.
#[gpui::test]
fn preservation_during_scan_number_field_composition_holds_restart(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use gpui::{EntityInputHandler as _, Focusable as _};

    let profile = Profile::new("w45-seal-scan-number-ime");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (_, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    let field = view.update(|window, cx| {
        window.activate_window();
        let field = viewer.update(cx, |v, cx| v.scan_margin_field_for_test(window, cx));
        window.focus(&field.focus_handle(cx), cx);
        field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "１２", Some(0..2), window, cx);
        });
        field
    });

    assert!(view.read(|cx| field.read(cx).is_composing()));
    assert!(
        gpui::TestAppContext::update(&view, is_changing),
        "IME composition in a focused Scan Cleanup number field must hold is_changing"
    );

    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(false),
        "IME composition in a Scan Cleanup number field must hold update preservation"
    );
    assert!(!view.read(sealed));
    view.update(|window, cx| {
        assert!(
            field
                .update(cx, |f, cx| f.marked_text_range(window, cx))
                .is_some(),
            "Scan Cleanup number field composition must survive held preservation"
        );
    });

    // Commit the composition and verify a new restart now succeeds.
    view.update(|window, cx| {
        field.update(cx, |f, cx| f.unmark_text(window, cx));
    });
    let ready2 = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready2.get(),
        Some(true),
        "preservation must succeed once Scan Cleanup field composition ends"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// An IME composition left open when focus moves to another field (without an explicit
/// `unmark_text`, as on Wayland IME disable) and the original field is hidden while
/// retained in memory (such as the search sidebar query field) must settle cleanly,
/// preserve its typed text, and allow subsequent update restarts to proceed.
#[gpui::test]
fn abandoned_composition_in_hidden_search_field_settles_and_allows_restart(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, test_support};
    use crate::viewport::RestartState;
    use gpui::{EntityInputHandler as _, Focusable as _};

    let profile = Profile::new("w45-seal-abandoned-ime");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (_, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    // Activate the window first so focus events run as in a real active window, then
    // open the search sidebar, draw so its query field is painted/focused and its
    // blur listener activates, and start an IME composition inside it.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    let search_field = view.update(|window, cx| {
        let field = viewer.update(cx, |v, cx| v.open_search_field_for_test(window, cx));
        window.draw(cx).clear(cx);
        field
    });
    view.run_until_parked();
    view.update(|window, cx| {
        search_field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "検索", Some(0..2), window, cx);
        });
    });
    assert!(view.read(|cx| search_field.read(cx).is_composing()));
    assert!(
        gpui::TestAppContext::update(&view, is_changing),
        "active composition in the focused search field must hold restart"
    );

    // Move keyboard focus to another field without calling unmark_text (Wayland IME
    // disable path), then hide the search sidebar while it retains its query Field.
    let other_field = view.update(|window, cx| {
        let other = viewer.update(cx, |v, cx| v.scan_margin_field_for_test(window, cx));
        window.focus(&other.focus_handle(cx), cx);
        window.draw(cx).clear(cx);
        other
    });
    view.run_until_parked();
    let _ = other_field;
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| v.toggle_sidebar(window, cx));
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "検索",
        "hiding the unfocused search field must keep its typed text"
    );
    assert!(
        !gpui::TestAppContext::update(&view, is_changing),
        "unfocused hidden field must no longer hold is_changing"
    );
    assert_eq!(
        view.read(|cx| viewer.read(cx).restart_state(cx)),
        RestartState::Ready
    );

    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "restart must go through once focus leaves the hidden composing field"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Real preservation completing during a thumbnail rail page reorder drag must hold
/// the restart and keep the drag intact so releasing performs the page reorder; a
/// scrollbar-only drag in the rail must not hold restart.
#[gpui::test]
fn preservation_completing_during_thumbnail_page_reorder_holds_restart(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use crate::viewport::RestartState;
    use gpui::{Modifiers, MouseButton, point, px};

    let profile = Profile::new("w45-seal-thumb-reorder");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let shown = profile.root.join("three.pdf");
        {
            let mut pdf = b"%PDF-1.7\n".to_vec();
            let mut offsets = Vec::new();
            for (index, object) in [
                "<< /Type /Catalog /Pages 2 0 R >>",
                "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
            ]
            .iter()
            .enumerate()
            {
                offsets.push(pdf.len());
                pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
            }
            let xref = pdf.len();
            pdf.extend(b"xref\n0 6\n0000000000 65535 f \n");
            for offset in offsets {
                pdf.extend(format!("{offset:010} 00000 n \n").bytes());
            }
            pdf.extend(
                format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes(),
            );
            std::fs::write(&shown, pdf).unwrap();
        }
        let revision = crate::engine::file_revision(&shown).unwrap();
        let mut edits = PilotEdit::new(shown.clone(), Some(profile.store.clone()));
        read(&mut edits, &revision);
        open_at(&mut edits, 1);
        let shared = cx.new(|cx| SharedDocument::new(shown.clone(), revision, Some(edits), cx));
        register(&shared, cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(shown, vec![PAGE; 3]);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let log_path = profile.root.join("session.jsonl");
    view.update(|window, cx| {
        cx.global_mut::<Session>().log = Trace::open(&log_path);
        window.activate_window();
        viewer.update(cx, |v, cx| v.toggle_sidebar(window, cx));
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    // A scrollbar-only drag in the thumbnail rail must NOT hold restart, and sealing cancels it.
    view.update(|_, cx| {
        viewer.update(cx, |v, _| v.set_rail_thumb_drag_for_test(Some(4.0)));
    });
    assert!(
        !gpui::TestAppContext::update(&view, is_changing),
        "scrollbar thumb drag must not count as a document-changing gesture"
    );
    assert_eq!(
        view.read(|cx| viewer.read(cx).restart_state(cx)),
        RestartState::Ready
    );
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    assert_eq!(
        view.read(|cx| viewer.read(cx).rail_thumb_drag_for_test()),
        None,
        "sealing must cancel a scrollbar drag in the rail"
    );
    gpui::TestAppContext::update(&view, |cx| {
        clear_update_restart(cx);
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));

    // Start real preservation (waiting on checkpoint write), then begin a real page
    // reorder drag in the thumbnail rail before preservation settles.
    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    assert_eq!(
        ready.get(),
        None,
        "preservation must still be in flight before writes drain"
    );

    let first = view
        .debug_bounds("thumb-label-1")
        .expect("thumb-label-1")
        .center();
    let second = view
        .debug_bounds("thumb-label-2")
        .expect("thumb-label-2")
        .center()
        + point(px(0.), px(20.));
    view.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
    view.simulate_mouse_move(second, MouseButton::Left, Modifiers::none());
    assert!(
        view.read(|cx| viewer.read(cx).rail_dropping_slot_for_test().is_some()),
        "dragging page 1 past page 2 must start a rail reorder drag"
    );
    assert!(gpui::TestAppContext::update(&view, is_changing));
    assert_eq!(
        view.read(|cx| viewer.read(cx).restart_state(cx)),
        RestartState::Busy,
        "rail page reorder drag must report Busy in restart_state"
    );

    // Let preservation finish while the page reorder drag is still held.
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(false),
        "preservation completing during a thumbnail page reorder must hold the restart"
    );
    assert!(!view.read(sealed));
    assert!(
        view.read(|cx| viewer.read(cx).rail_dropping_slot_for_test().is_some()),
        "held page reorder drag must stay intact when preservation holds"
    );

    // Release the pointer to perform the real page reorder, then start a new restart.
    view.simulate_mouse_up(second, MouseButton::Left, Modifiers::none());
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| viewer.read(cx).rail_dropping_slot_for_test()),
        None,
        "releasing the pointer must end the rail reorder drag"
    );
    let logged = std::fs::read_to_string(&log_path).unwrap_or_default();
    let events: Vec<serde_json::Value> = logged
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e["event"] == "page-operation-started" && e["operation"] == "reorder"),
        "releasing the held thumbnail drag must start the real PageOp::Move, log={logged:?}"
    );
    let _ = shared;

    let ready2 = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready2.get(),
        Some(true),
        "a new restart must succeed once the thumbnail page reorder settles"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Deactivating and reactivating a window mid-IME-composition must NOT prematurely commit the
/// preedit: while inactive the logically focused composing field still holds update restart,
/// committing after reactivation produces exactly one string and one undo step, and cancelling
/// after reactivation cleanly restores the text before composition.
#[gpui::test]
fn composition_survives_window_deactivation_holds_restart_and_commits_or_cancels_once(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use gpui::{EntityInputHandler as _, Focusable as _};

    let profile = Profile::new("w45-seal-ime-deactivate");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let (_, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    let search_field = view.update(|window, cx| {
        let field = viewer.update(cx, |v, cx| v.open_search_field_for_test(window, cx));
        field.update(cx, |f, cx| f.sync_text("pre ", false, Some(window), cx));
        window.focus(&field.focus_handle(cx), cx);
        window.draw(cx).clear(cx);
        field
    });
    view.run_until_parked();

    // Start composition, then deactivate the window (Alt-Tab mid-conversion).
    view.update(|window, cx| {
        search_field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "にほんご", Some(0..4), window, cx);
        });
    });
    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "pre にほんご"
    );
    assert!(view.read(|cx| search_field.read(cx).is_composing()));

    view.deactivate_window();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.run_until_parked();

    view.update(|window, cx| {
        assert!(!window.is_window_active());
        assert!(
            search_field.focus_handle(cx).is_focused(window),
            "deactivating the window must keep logical focus on the composing field"
        );
        assert!(
            search_field
                .update(cx, |f, cx| f.marked_text_range(window, cx))
                .is_some(),
            "deactivating the window must leave the marked IME range intact"
        );
    });
    assert!(
        gpui::TestAppContext::update(&view, is_changing),
        "a focused composing field in an inactive window must still hold is_changing"
    );

    // An update restart started while the window is inactive must still be held.
    let held = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        held.get(),
        Some(false),
        "a focused composing field in an inactive window must hold update restart"
    );
    assert!(!view.read(sealed));

    // Reactivate the window and deliver the final IME string: exactly one text and one undo step.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        search_field.update(cx, |f, cx| {
            f.replace_text_in_range(None, "日本語", window, cx);
        });
    });
    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "pre 日本語",
        "committing after window deactivation must insert the final string once, not duplicate it"
    );
    assert!(!view.read(|cx| search_field.read(cx).is_composing()));
    assert!(!gpui::TestAppContext::update(&view, is_changing));

    view.dispatch_action(crate::field::Undo);
    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "pre ",
        "one Undo after commit must revert the entire composition in a single step"
    );

    // Repeat deactivation + reactivation with a cancel (empty preedit): restores prior text cleanly.
    view.update(|window, cx| {
        search_field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "かな", Some(0..2), window, cx);
        });
    });
    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "pre かな"
    );
    view.deactivate_window();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.run_until_parked();
    assert!(gpui::TestAppContext::update(&view, is_changing));

    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        search_field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "", None, window, cx);
        });
    });
    assert_eq!(
        view.read(|cx| search_field.read(cx).text().to_owned()),
        "pre ",
        "cancelling composition after window deactivation must restore pre-composition text"
    );
    assert!(!view.read(|cx| search_field.read(cx).is_composing()));
    assert!(!gpui::TestAppContext::update(&view, is_changing));

    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "restart must succeed once composition has ended"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Switching tabs via the keyboard mid-thumbnail page reorder drag and releasing over the other
/// tab must cancel the hidden tab's rail drag, leave page order unchanged, and allow an update
/// restart to succeed without ever returning to the first tab.
#[gpui::test]
fn switching_tabs_during_thumbnail_page_reorder_cancels_drag_and_allows_restart(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, test_support};
    use crate::viewport::RestartState;
    use gpui::{Modifiers, MouseButton, point, px};

    let profile = Profile::new("w45-seal-thumb-tab-switch");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let first_pdf = profile.root.join("three.pdf");
        {
            let mut pdf = b"%PDF-1.7\n".to_vec();
            let mut offsets = Vec::new();
            for (index, object) in [
                "<< /Type /Catalog /Pages 2 0 R >>",
                "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
            ]
            .iter()
            .enumerate()
            {
                offsets.push(pdf.len());
                pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
            }
            let xref = pdf.len();
            pdf.extend(b"xref\n0 6\n0000000000 65535 f \n");
            for offset in offsets {
                pdf.extend(format!("{offset:010} 00000 n \n").bytes());
            }
            pdf.extend(
                format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes(),
            );
            std::fs::write(&first_pdf, pdf).unwrap();
        }
        let revision = crate::engine::file_revision(&first_pdf).unwrap();
        let mut edits = PilotEdit::new(first_pdf.clone(), Some(profile.store.clone()));
        read(&mut edits, &revision);
        open_at(&mut edits, 1);
        let shared = cx.new(|cx| SharedDocument::new(first_pdf.clone(), revision, Some(edits), cx));
        register(&shared, cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(first_pdf, vec![PAGE; 3]);
        let mut seed1 = Seed::opened(Ok(opened));
        seed1.tab.shared = Some(shared);
        let (_, seed2) = profile.changed("two.pdf", cx);
        window::open(options, vec![seed1, seed2], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let (tab1_id, viewer1, tab2_id) = cx.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        (tabs[0].0.clone(), tabs[0].3.clone(), tabs[1].0.clone())
    });
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let log_path = profile.root.join("session.jsonl");
    gpui::TestAppContext::update(&view, |cx| {
        cx.global_mut::<Session>().log = Trace::open(&log_path);
        handle
            .update(cx, |workspace, window, cx| {
                workspace.activate(&tab1_id, window, cx);
            })
            .unwrap();
    });
    view.update(|window, cx| {
        window.activate_window();
        viewer1.update(cx, |v, cx| v.toggle_sidebar(window, cx));
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    // Begin a real thumbnail page reorder drag on tab 1.
    let first = view
        .debug_bounds("thumb-label-1")
        .expect("thumb-label-1")
        .center();
    let second = view
        .debug_bounds("thumb-label-2")
        .expect("thumb-label-2")
        .center()
        + point(px(0.), px(20.));
    view.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
    view.simulate_mouse_move(second, MouseButton::Left, Modifiers::none());
    assert!(
        view.read(|cx| viewer1.read(cx).rail_dropping_slot_for_test().is_some()),
        "dragging page 1 past page 2 must start a rail reorder drag"
    );
    assert!(gpui::TestAppContext::update(&view, is_changing));

    // Switch to tab 2 with the keyboard while the mouse button is held, then release over tab 2.
    view.dispatch_action(crate::shell::commands::NextTab);
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| handle.read(cx).unwrap().agent_tabs().0.cloned()),
        Some(tab2_id),
        "NextTab must switch to tab 2"
    );
    view.simulate_mouse_up(second, MouseButton::Left, Modifiers::none());
    view.run_until_parked();

    // Without going back to tab 1, verify its drag is cleared, page order is unchanged,
    // and an update restart proceeds cleanly.
    assert_eq!(
        view.read(|cx| viewer1.read(cx).rail_dropping_slot_for_test()),
        None,
        "hiding tab 1 during a thumbnail drag must clear its dropping state"
    );
    assert!(
        !gpui::TestAppContext::update(&view, is_changing),
        "hidden tab must not keep is_changing set after tab switch"
    );
    assert_eq!(
        view.read(|cx| viewer1.read(cx).restart_state(cx)),
        RestartState::Ready
    );
    let logged = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        !logged.contains("\"page-operation-started\""),
        "cancelling drag on tab switch must leave page order unchanged, log={logged:?}"
    );

    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "update restart must succeed without returning to the first tab"
    );

    std::fs::remove_dir_all(&profile.root).unwrap();
}

#[gpui::test]
fn moving_a_tab_refocuses_its_composing_bookmark_title(cx: &mut gpui::TestAppContext) {
    use gpui::{EntityInputHandler as _, Focusable as _};
    let profile = Profile::new("moving-composing-bookmark");
    let writes = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let path = profile.root.join("book.pdf");
        std::fs::write(&path, blank()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(profile.store.clone()));
        read(&mut edits, &revision);
        edits.import_metadata(Metadata {
            bookmarks: Some(vec![serde_json::json!({
                "title": "Old title",
                "pageIndex": 0,
                "namedDest": null,
                "bold": false,
                "italic": false,
                "color": null,
                "items": []
            })]),
            ..Default::default()
        });
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        register(&shared, cx);
        window::open(options, vec![seed(&shared, cx)], None, cx);
        writes
    });
    settle(&writes, &profile.checkpoints, cx);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    handle
        .update(cx, |w, window, cx| {
            window.activate_window();
            let viewer = w.active_viewer().unwrap().clone();
            let tab = w.agent_tabs().0.unwrap().clone();
            let field = viewer.update(cx, |v, cx| v.start_bookmark_rename_for_test(window, cx));
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "第１章", Some(0..3), window, cx)
            });
            let other = cx.focus_handle();
            window.focus(&other, cx);
            assert!(field.read(cx).is_composing());
            w.transfer(&tab, window::Target::NewWindow, window, cx);
            assert_eq!(w.active_viewer(), Some(&viewer));
            assert!(field.read(cx).is_composing());
            assert_eq!(field.read(cx).text(), "第１章");
            assert!(field.focus_handle(cx).is_focused(window));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1);
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// An unfocused bookmark rename with an active IME composition is kept before draft proof so
/// sealing and restarting preserves the exact title the reader saw.
#[gpui::test]
fn unfocused_composing_bookmark_title_survives_full_update_restart(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use gpui::EntityInputHandler as _;

    let profile = Profile::new("w45-unfocused-composing-bookmark");
    let mut before = cx.new_app();
    let (writes, shared) = before.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let path = profile.root.join("book.pdf");
        std::fs::write(&path, blank()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(profile.store.clone()));
        read(&mut edits, &revision);
        edits.import_metadata(Metadata {
            bookmarks: Some(vec![serde_json::json!({
                "title": "Old title",
                "pageIndex": 0,
                "namedDest": null,
                "bold": false,
                "italic": false,
                "color": null,
                "items": []
            })]),
            ..Default::default()
        });
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        register(&shared, cx);
        let seed = seed(&shared, cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, &mut before);

    let handle = before.read(|cx| workspaces(cx)[0]);
    let viewer = before.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), &before);

    let (field, _other) = view.update(|window, cx| {
        window.activate_window();
        let field = viewer.update(cx, |viewer, cx| {
            viewer.start_bookmark_rename_for_test(window, cx)
        });
        field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "第１章", Some(0..3), window, cx);
        });
        // Move focus elsewhere without ending the composition.
        let other = cx.focus_handle();
        window.focus(&other, cx);
        (field, other)
    });
    view.run_until_parked();

    view.read(|cx| {
        assert!(field.read(cx).is_composing());
        assert!(viewer.read(cx).is_typing_bookmark_title());
        assert_eq!(field.read(cx).text(), "第１章");
    });
    assert!(!gpui::TestAppContext::update(&view, is_changing));

    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "restart must keep unfocused composing bookmark title before sealing"
    );

    // Seal during handover and finish the restart cleanly.
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    assert!(view.read(sealed));
    assert!(
        !view.read(|cx| viewer.read(cx).is_typing_bookmark_title()),
        "kept rename closes its inline field before sealing"
    );

    gpui::TestAppContext::update(&view, finish_update_restart);
    let preserved = gpui::TestAppContext::update(&view, preserve);
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert!(futures::executor::block_on(preserved));

    // Recover the document in a fresh start and verify the exact bookmark title is restored.
    let revision = crate::engine::file_revision(&profile.root.join("book.pdf")).unwrap();
    let mut recovered_edits = claim(&profile.checkpoints)
        .unwrap()
        .recovered
        .into_values()
        .next()
        .unwrap()
        .unwrap()
        .edits;
    recovered_edits.import(vec![], &revision).unwrap();
    recovered_edits.import_metadata(Metadata {
        bookmarks: Some(vec![serde_json::json!({
            "title": "Old title",
            "pageIndex": 0,
            "namedDest": null,
            "bold": false,
            "italic": false,
            "color": null,
            "items": []
        })]),
        ..Default::default()
    });
    let restored = recovered_edits.metadata().bookmarks.as_deref().unwrap();
    assert_eq!(restored[0]["title"], "第１章");
    assert_eq!(
        view.read(|cx| {
            shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_deref()
                .unwrap()[0]["title"]
                .clone()
        }),
        serde_json::json!("第１章")
    );
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// If a restart is cancelled after keeping an unfocused composing bookmark rename, the detached
/// old rename field cannot duplicate it and the reader can continue renaming the bookmark cleanly.
#[gpui::test]
fn cancelled_restart_after_keeping_unfocused_bookmark_composition_lets_reader_continue_without_duplication(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, sealed, test_support};
    use gpui::EntityInputHandler as _;

    let profile = Profile::new("w45-cancelled-after-keep");
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        test_support::install_mock(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        let path = profile.root.join("cancel.pdf");
        std::fs::write(&path, blank()).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(profile.store.clone()));
        read(&mut edits, &revision);
        edits.import_metadata(Metadata {
            bookmarks: Some(vec![serde_json::json!({
                "title": "Old title",
                "pageIndex": 0,
                "namedDest": null,
                "bold": false,
                "italic": false,
                "color": null,
                "items": []
            })]),
            ..Default::default()
        });
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        register(&shared, cx);
        let seed = seed(&shared, cx);
        window::open(options, vec![seed], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    let (bookmark_field, _other) = view.update(|window, cx| {
        window.activate_window();
        let bookmark_field = viewer.update(cx, |viewer, cx| {
            viewer.start_bookmark_rename_for_test(window, cx)
        });
        bookmark_field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "仮題", Some(0..2), window, cx);
        });
        // Move focus away without ending the composition.
        let other = cx.focus_handle();
        window.focus(&other, cx);
        (bookmark_field, other)
    });
    view.run_until_parked();

    // Start restart (which keeps the unfocused composing bookmark title), seal, then cancel.
    let ready = gpui::TestAppContext::update(&view, |cx| {
        let ready = Rc::new(Cell::new(None));
        let done = ready.clone();
        begin_update_restart(move |ok, _| done.set(Some(ok.is_ok())), cx);
        ready
    });
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &profile.checkpoints);
    }
    assert_eq!(ready.get(), Some(true));
    gpui::TestAppContext::update(&view, |cx| {
        test_support::set_state(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_for_update_restart(cx);
    });
    assert!(view.read(sealed));
    gpui::TestAppContext::update(&view, |cx| {
        cancel_update_restart(cx);
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
    });
    view.run_until_parked();
    assert!(!view.read(sealed));

    // Bookmark title: the detached old rename field can no longer mutate the outline, and the
    // reader can continue renaming the bookmark cleanly.
    view.read(|cx| {
        assert!(!viewer.read(cx).is_typing_bookmark_title());
        assert_eq!(
            shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_deref()
                .unwrap()[0]["title"],
            "仮題"
        );
    });
    view.update(|window, cx| {
        // Even a late event delivered to the detached old Field cannot duplicate the bookmark.
        bookmark_field.update(cx, |f, cx| {
            f.replace_text_in_range(None, "仮題", window, cx);
        });
        viewer.update(cx, |viewer, cx| {
            viewer.type_bookmark_title("確定題", window, cx);
            viewer.commit_inline_editors(window, cx);
        });
    });
    view.run_until_parked();
    view.read(|cx| {
        assert_eq!(
            shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .bookmarks
                .as_deref()
                .unwrap()[0]["title"],
            "確定題"
        );
    });
    std::fs::remove_dir_all(&profile.root).unwrap();
}

/// Restore a stored working revision and a source with draft-only edits through real claims.
#[gpui::test]
fn scan_choices_survive_restart_and_a_second_crash(
    cx: &mut gpui::TestAppContext,
    next: &mut gpui::TestAppContext,
    later: &mut gpui::TestAppContext,
) {
    let profile = Profile::new("scan-bound-restart");
    let (writes, documents) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        cx.global_mut::<Session>().profile = Some(profile.root.clone());
        let (shared, seed) = profile.unnamed("Combined.pdf", cx);
        let (source, other) = profile.changed("book.pdf", cx);
        window::open(options, vec![seed, other], None, cx);
        (writes, [shared, source])
    });
    settle(&writes, &profile.checkpoints, cx);
    cx.update(|cx| {
        for doc in &documents {
            doc.update(cx, |d, cx| {
                assert!(d.edit_scan(1, |o| o.edit_page(1, |p| p.excluded = true), cx))
            });
        }
    });
    settle(&writes, &profile.checkpoints, cx);
    cx.read(|cx| {
        let book = documents[1].read(cx);
        let (digest, _) = book
            .scan_checkpoint()
            .expect("no checkpoint before restart");
        assert_eq!(
            digest,
            crate::preview_cache::hash_file(&profile.root.join("book.pdf")).unwrap()
        );
    });
    drop(documents);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    cx.update(finish_update_restart);
    settle(&writes, &profile.checkpoints, cx);
    for (stage, app) in [("update restart", next), ("second crash", later)] {
        let (writes, _open) = profile.reopen(app);
        let docs = app.update(|cx| {
            cx.global_mut::<Session>().profile = Some(profile.root.clone());
            let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
            assert_eq!(tabs.len(), 2);
            let docs = tabs
                .into_iter()
                .map(|tab| tab.3.read(cx).shared().unwrap().clone())
                .collect::<Vec<_>>();
            for doc in &docs {
                doc.update(cx, |d, cx| d.open_scan(1, cx));
            }
            docs
        });
        settle(&writes, &profile.checkpoints, app);
        app.read(|cx| {
            for doc in docs {
                let doc = doc.read(cx);
                assert!(
                    doc.scan.options.page(1).excluded,
                    "lost {} after {stage}",
                    doc.name()
                );
            }
        });
    }
    std::fs::remove_dir_all(profile.root).unwrap();
}
