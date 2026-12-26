//! W45: the restart for an update keeps unsaved work and asks only about work that is not on disk.
use super::*;
use crate::history::metadata::{Metadata, Opening};
use crate::store::{
    directory::{Change, Init, Mutation, Name, Source},
    drill::testing as hooks,
    manifest::{DOCUMENTS_DIR, PreparedOpen},
};
use crate::viewport::Viewer;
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
    cx.update(|cx| begin_update_restart(move |written, _| answer.set(Some(written)), cx));
    ready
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
    let refused = ask_restart(cx);
    for _ in 0..10 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            if let Job::Barrier(done) = job {
                let _ = done.send(false);
            }
        }
    }
    assert_eq!((refused.get(), dialogs(cx)), (Some(false), 0));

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
        .keep_copy();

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

/// The tab of the only document in the only window.
fn only_viewer(
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, Entity<crate::viewport::Viewer>) {
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |window, _, _| window.agent_tabs().1[0].3.clone())
        .unwrap();
    (handle, viewer)
}

/// A generated tab without a checkpoint writer cannot come back. Save must ask for a path,
/// and cancelling the picker must leave both the tab and its unsaved work in this session.
#[gpui::test]
fn w45_generated_tab_prompts_on_update_restart(cx: &mut gpui::TestAppContext) {
    let profile = Profile::new("w45-generated-restart");
    let generated = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (generated, seed) = profile.unnamed("Combined.pdf", cx);
        window::open(options, vec![seed], None, cx);
        generated
    });
    cx.run_until_parked();
    let (handle, viewer) = only_viewer(cx);
    let ready = ask_restart(cx);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "down enter");
    assert!(
        cx.did_prompt_for_new_path(),
        "Save must open the Save As picker"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(ready.get(), None, "cancelled Save As must cancel restart");
    assert!(cx.read(|cx| generated.read(cx).dirty()));
    assert!(cx.read(can_restart));
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// A label as the file has it, without the engine that writes one.
fn label_in_the_file(edits: &mut PilotEdit, revision: &str) {
    let mut note = crate::pilot_edit::NoteDraft::sticky(0, PAGE, [40., 600.], "#1f2937").unwrap();
    note.text = "Before".into();
    let mut other = PilotEdit::new("label.pdf".into(), None);
    other.accept_sticky(note).unwrap();
    let mut label = other.live().next().unwrap().clone();
    label.kind = crate::history::annotations::Kind::TextBox;
    label.fields.remove("contents");
    label.fields.insert("text".into(), "Before".into());
    label.fields.insert("fontSize".into(), 14.into());
    edits.import(vec![label], revision).unwrap();
}

/// The engine is not there, so the text of the label cannot be made: the restart waits all the same.
#[gpui::test]
fn the_restart_waits_for_a_label_of_the_assistant(cx: &mut gpui::TestAppContext) {
    label_and_restart(false, cx);
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn the_restart_brings_a_label_of_the_assistant_back_and_takes_no_later_one(
    cx: &mut gpui::TestAppContext,
) {
    label_and_restart(true, cx);
}

/// An external client changes a label. Its text is still being shaped when the user restarts, and
/// again when the same request comes while the app is ending.
fn label_and_restart(engine: bool, cx: &mut gpui::TestAppContext) {
    use crate::{
        application::update::{StateSummary, test_support},
        viewport::agent::Run,
    };
    use serde_json::{Value, json};

    let profile = Profile::new("w45-assistant-label");
    let (writes, shared, label) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let (shared, seed) = profile.changed("one.pdf", cx);
        let label = shared.update(cx, |document, cx| {
            let mut edits = document.edits.clone().unwrap();
            if engine {
                edits
                    .free_text(0, PAGE, [40., 550., 300., 610.], 14., "Before")
                    .unwrap();
            } else {
                let file = profile.root.join("one.pdf");
                label_in_the_file(&mut edits, &crate::engine::file_revision(&file).unwrap());
            }
            let label = edits.live().next().unwrap().identity.id.clone();
            document.set_edits("", edits, cx);
            label
        });
        window::open(options, vec![seed], None, cx);
        (writes, shared, label)
    });
    settle(&writes, &profile.checkpoints, cx);
    let (handle, viewer) = only_viewer(cx);
    let act = |cx: &mut gpui::TestAppContext, id: &str, input: Value| {
        handle
            .update(cx, |_, window, cx| {
                viewer.update(cx, |viewer, cx| {
                    viewer.agent_action(id, input.as_object().unwrap(), false, window, cx)
                })
            })
            .unwrap()
    };
    let write = |cx: &mut gpui::TestAppContext, text: &str| {
        let input = json!({"id": label.as_str(), "text": text});
        match act(cx, "annotation.update_note", input) {
            Ok(Run::Change(wait, _)) => wait,
            Ok(_) => panic!("the label was not shaped first"),
            Err(error) => panic!("{error}"),
        }
    };
    let text = |cx: &mut gpui::TestAppContext| {
        cx.read(|cx| {
            let edits = shared.read(cx).edits.clone().unwrap();
            edits.get(&label).unwrap().fields["text"].clone()
        })
    };
    let state = |state: fn(String) -> StateSummary, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| test_support::set_state(state("0.2.0".into()), cx));
    };
    cx.update(|cx| {
        let version = "0.2.0".into();
        test_support::install_mock(StateSummary::Ready { version }, cx);
    });

    // Nothing has run yet: the text is held in its worker.
    let mut wait = write(cx, "Written in time");
    assert_eq!(ask_restart(cx).get(), Some(false), "the edit is under way");
    state(
        |version| StateSummary::Held {
            version,
            refusal: false,
        },
        cx,
    );
    settle(&writes, &profile.checkpoints, cx);
    let answer = cx.update(|cx| (wait.poll)(cx)).unwrap();
    assert_eq!(answer.is_ok(), engine);
    let kept = if engine { "Written in time" } else { "Before" };
    assert_eq!(text(cx), kept);

    let ready = ask_restart(cx);
    state(|version| StateSummary::Preserving { version }, cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (Some(true), 0));
    let holds = |bytes: &Vec<u8>| bytes.windows(kept.len()).any(|at| at == kept.as_bytes());
    assert_eq!(profile.stored().values().any(holds), engine);

    // The last proof is over. A text that is ready only now is not taken any more.
    state(|version| StateSummary::Rechecking { version }, cx);
    let before = profile.stored();
    let mut late = write(cx, "Written too late");
    settle(&writes, &profile.checkpoints, cx);
    let answer = cx.update(|cx| (late.poll)(cx)).unwrap();
    assert_eq!(
        answer.unwrap_err().contains("restarting to install"),
        engine
    );
    let refused = act(cx, "document.set_opening_page", json!({"page": 1}));
    assert!(refused.is_err_and(|error| error.contains("restarting to install")));
    let refused = act(cx, "annotation.delete", json!({"id": label.as_str()}));
    assert!(refused.is_err());
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(text(cx), kept);
    assert_eq!(profile.stored(), before, "nothing changed after the proof");

    // The restart is given up: the same request works again.
    state(|version| StateSummary::Ready { version }, cx);
    assert!(act(cx, "annotation.delete", json!({"id": label.as_str()})).is_ok());
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// The notice of a postponed restart asks for a Save. The second restart comes while that Save still
/// writes, and the third once the file has it.
#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn the_restart_goes_on_only_once_the_save_it_asked_for_is_in_the_file(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{StateSummary, test_support};

    let profile = Profile::new("w45-save-while-held");
    let file = profile.root.join("one.pdf");
    let (writes, shared, gate) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let (shared, seed) = profile.changed("one.pdf", cx);
        window::open(options, vec![seed], None, cx);
        let gate = cx.global::<Session>().readers.push_open_gate();
        test_support::install_mock(
            StateSummary::Held {
                version: "0.2.0".into(),
                refusal: false,
            },
            cx,
        );
        (writes, shared, gate)
    });
    settle(&writes, &profile.checkpoints, cx);
    // The file has one page, and the engine refuses to open it at a second one.
    edit(&shared, 0, cx);
    settle(&writes, &profile.checkpoints, cx);
    let (handle, viewer) = only_viewer(cx);

    handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |viewer, cx| viewer.agent_save(window, cx));
        })
        .unwrap();
    assert!(cx.read(|cx| shared.read(cx).saving));
    assert_eq!(
        std::fs::read(&file).unwrap(),
        blank(),
        "nothing is written yet"
    );
    assert_eq!(ask_restart(cx).get(), Some(false), "the Save is under way");

    cx.run_until_parked();
    assert!(!cx.read(|cx| shared.read(cx).dirty()));
    let saved = std::fs::read(&file).unwrap();
    assert_ne!(saved, blank(), "the Save is in the file");
    // The view opens the new bytes with a reader that needs no engine thread.
    let _shown = cx.update(|cx| {
        let path = shared.read(cx).view_path();
        cx.global::<Session>().readers.inert_pdf(path, PAGE)
    });
    gate.send(Ok(())).unwrap();
    settle(&writes, &profile.checkpoints, cx);

    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (Some(true), 0));
    cx.update(finish_update_restart);
    settle(&writes, &profile.checkpoints, cx);
    let restored = claim(&profile.checkpoints).unwrap();
    assert_eq!(
        (restored.claim.documents(), restored.recovered.len()),
        (1, 0),
        "its tab reopens from the file, with nothing left to recover"
    );
    drop(restored);
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// Don't Save is an answer about the work it was asked for. The user types on in another window
/// of the same document while the updater looks at the download once more.
fn type_after_dont_save(fenced: bool, cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    use serde_json::json;
    const LATE: &str = "Written after the answer";

    let profile = Profile::new(&format!("w45-late-note-{fenced}"));
    let (writes, shared, note) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let (shared, first) = profile.changed("one.pdf", cx);
        let note = shared.update(cx, |document, cx| {
            let mut edits = document.edits.clone().unwrap();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, PAGE, [40., 600.], "#1f2937").unwrap();
            note.text = "Before".into();
            edits.accept_sticky(note).unwrap();
            let id = edits.live().next().unwrap().identity.id.clone();
            document.set_edits("", edits, cx);
            id
        });
        let second = seed(&shared, cx);
        window::open(options.clone(), vec![first], None, cx);
        window::open(options, vec![second], None, cx);
        let version = "0.2.0".into();
        test_support::install_mock(StateSummary::Ready { version }, cx);
        (writes, shared, note)
    });
    let first = cx.update(preserve);
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(first));
    let windows = cx.read(workspaces);
    let viewers: Vec<_> = windows
        .iter()
        .map(|window| {
            window
                .update(cx, |window, _, _| window.agent_tabs().1[0].3.clone())
                .unwrap()
        })
        .collect();
    let open_note = |window: usize, cx: &mut gpui::TestAppContext| {
        windows[window]
            .update(cx, |_, window_, cx| {
                viewers[window].update(cx, |viewer, cx| {
                    let input = json!({"id": note.as_str()});
                    let input = input.as_object().unwrap();
                    viewer
                        .agent_action("annotation.open_note", input, false, window_, cx)
                        .map(|_| ())
                })
            })
            .unwrap()
    };

    // The disk is full: the newest edit has no recovery copy, so the restart asks.
    hooks::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    edit(&shared, 2, cx);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (None, 1));
    let asking = cx.read(|cx| {
        let asks = |viewer: &Entity<Viewer>| viewer.read(cx).dialog_kind() == Some("confirm-close");
        viewers.iter().position(asks).unwrap()
    });
    let other = 1 - asking;
    // Its card is open and says what the document says: no work to ask about.
    open_note(other, cx).unwrap();
    cx.simulate_keystrokes(windows[asking].window(), "down down enter");
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!((ready.get(), dialogs(cx)), (Some(true), 0));
    hooks::clear();

    if fenced {
        let version = "0.2.0".into();
        cx.update(|cx| test_support::set_state(StateSummary::Rechecking { version }, cx));
    }
    let mut typing = gpui::VisualTestContext::from_window(windows[other].window(), cx);
    typing.update(|window, _| window.activate_window());
    typing.run_until_parked();
    typing.simulate_input(LATE);
    typing.run_until_parked();
    let text = |cx: &mut gpui::TestAppContext| {
        cx.read(|cx| viewers[other].read(cx).note_draft(cx).unwrap().text)
    };
    let taken = text(cx).contains(LATE);
    // The same card in the window that asked.
    let opened = open_note(asking, cx).is_ok();

    cx.update(finish_update_restart);
    // The exit writes what is left.
    let last = cx.update(preserve);
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(last));
    let on_disk = profile
        .stored()
        .values()
        .any(|bytes| bytes.windows(LATE.len()).any(|at| at == LATE.as_bytes()));
    assert_eq!(on_disk, taken, "typed text is lost");
    assert_eq!(taken, !fenced, "the field takes text only without a fence");
    assert_eq!(opened, !fenced, "a card opens only without a fence");
    assert_eq!(
        cx.read(|cx| shared.read(cx).dirty()),
        !fenced,
        "Don't Save still holds for what it was asked for"
    );
    std::fs::remove_dir_all(profile.root).unwrap();
}

#[gpui::test]
fn a_note_takes_no_text_after_the_last_check_of_a_restart(cx: &mut gpui::TestAppContext) {
    type_after_dont_save(true, cx);
}

#[gpui::test]
fn dont_save_does_not_cover_a_text_typed_after_it(cx: &mut gpui::TestAppContext) {
    type_after_dont_save(false, cx);
}

/// Two windows, each with one changed PDF. The second PDF has a note and a bookmark.
fn two_windows(
    profile: &Profile,
    cx: &mut gpui::TestAppContext,
) -> (
    mpsc::Receiver<Job>,
    Entity<SharedDocument>,
    WorkspaceHandle,
    Entity<Viewer>,
) {
    let (writes, shared) = cx.update(|cx| {
        let (options, writes) = profile.app(cx);
        let one = profile.changed("one.pdf", cx).1;
        let (shared, two) = profile.changed("two.pdf", cx);
        shared.update(cx, |document, cx| {
            let mut edits = document.edits.clone().unwrap();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, PAGE, [40., 600.], "#1f2937").unwrap();
            note.text = "Before".into();
            edits.accept_sticky(note).unwrap();
            let bookmark = serde_json::json!({"title": "Before", "pageIndex": 0, "items": []});
            let next = Metadata {
                bookmarks: Some(vec![
                    bookmark,
                    serde_json::json!({"title": "Second", "pageIndex": 0, "items": []}),
                ]),
                ..edits.metadata().clone()
            };
            assert!(edits.set_metadata(next).unwrap());
            document.set_edits("", edits, cx);
        });
        window::open(options.clone(), vec![one], None, cx);
        window::open(options, vec![two], None, cx);
        (writes, shared)
    });
    settle(&writes, &profile.checkpoints, cx);
    let handle = cx.read(|cx| workspaces(cx)[1]);
    let viewer = handle
        .update(cx, |window, _, _| window.agent_tabs().1[0].3.clone())
        .unwrap();
    (writes, shared, handle, viewer)
}

/// An input method composes in a field of the window that does not ask for the restart. Text that
/// it takes up again equals the old one at first, and is no edit yet.
#[gpui::test]
fn the_restart_waits_for_text_that_is_still_composed(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;
    for (index, title) in [true, false].into_iter().enumerate() {
        let profile = Profile::new(&format!("w45-composed-{index}"));
        let mut app = cx.new_app();
        let (writes, shared, handle, viewer) = two_windows(&profile, &mut app);
        let field = handle
            .update(&mut app, |_, window, cx| {
                viewer.update(cx, |viewer, cx| {
                    if title {
                        viewer.type_bookmark_title("Before", window, cx);
                        return viewer.bookmark_title_field().unwrap();
                    }
                    let id = viewer_note(&shared, cx);
                    let input = serde_json::json!({ "id": id });
                    let input = input.as_object().unwrap();
                    let opened =
                        viewer.agent_action("annotation.open_note", input, false, window, cx);
                    assert!(opened.is_ok());
                    viewer.note_field().unwrap()
                })
            })
            .unwrap();
        let compose = |text: Option<&str>, app: &mut gpui::TestAppContext| {
            handle
                .update(app, |_, window, cx| {
                    field.update(cx, |field, cx| match text {
                        Some(text) => {
                            field.replace_and_mark_text_in_range(Some(0..6), text, None, window, cx)
                        }
                        None => field.unmark_text(window, cx),
                    });
                })
                .unwrap();
            app.run_until_parked();
        };
        compose(Some("Before"), &mut app);
        assert!(!app.read(|cx| viewer.read(cx).has_unsaved_note(cx)));
        let ready = ask_restart(&mut app);
        settle(&writes, &profile.checkpoints, &mut app);
        assert_eq!(ready.get(), Some(false), "title: {title}");
        assert!(
            app.read(|cx| field.read(cx).is_composing()),
            "nothing is taken away from the input method"
        );

        // The text is as it was: nothing is left to wait for.
        compose(None, &mut app);
        let ready = ask_restart(&mut app);
        settle(&writes, &profile.checkpoints, &mut app);
        assert_eq!(ready.get(), Some(true), "title: {title}");
        assert!(app.update(restart_keeps_all));

        // It begins again after the proof.
        if title {
            handle
                .update(&mut app, |_, window, cx| {
                    viewer.update(cx, |viewer, cx| {
                        viewer.type_bookmark_title("Before", window, cx)
                    });
                })
                .unwrap();
            let field = app.read(|cx| viewer.read(cx).bookmark_title_field().unwrap());
            handle
                .update(&mut app, |_, window, cx| {
                    field.update(cx, |field, cx| {
                        field.replace_and_mark_text_in_range(None, "ni", None, window, cx)
                    });
                })
                .unwrap();
            assert!(!app.update(restart_keeps_all), "the update can still stop");
        }
        std::fs::remove_dir_all(profile.root).unwrap();
    }
}

fn viewer_note(shared: &Entity<SharedDocument>, cx: &App) -> String {
    let edits = shared.read(cx).edits.as_ref().unwrap();
    edits.live().next().unwrap().identity.id.clone()
}

/// The updater looks at the download once more after the work was read back from the disk. An edit
/// of that time was not, so the installer must not be released.
#[gpui::test]
fn an_edit_between_the_proof_and_the_hand_over_stops_the_update(cx: &mut gpui::TestAppContext) {
    let profile = Profile::new("w45-late-edit");
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    let restart = |cx: &mut gpui::TestAppContext| {
        let ready = ask_restart(cx);
        settle(&writes, &profile.checkpoints, cx);
        assert_eq!(ready.get(), Some(true));
    };
    assert!(
        !cx.update(restart_keeps_all),
        "no restart has proven anything"
    );
    restart(cx);
    assert!(cx.update(restart_keeps_all));
    edit(&shared, 3, cx);
    assert!(!cx.update(restart_keeps_all));

    // The next restart proves that too. Then a finished title waits in its field.
    cx.update(clear_update_restart);
    restart(cx);
    assert!(cx.update(restart_keeps_all));
    handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |viewer, cx| {
                viewer.type_bookmark_title("After the proof", window, cx)
            });
        })
        .unwrap();
    assert!(!cx.update(restart_keeps_all));
    cx.read(|cx| {
        let edits = shared.read(cx).edits.as_ref().unwrap();
        let bookmarks = edits.metadata().bookmarks.as_ref().unwrap();
        assert_eq!(
            bookmarks[0]["title"], "After the proof",
            "it is an edit now"
        );
    });
    std::fs::remove_dir_all(profile.root).unwrap();
}

/// After the installer is released the windows still receive input while the final checkpoint waits.
#[gpui::test]
fn the_other_window_cannot_edit_after_installer_handoff(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    use gpui::{Modifiers, MouseButton::Left, VisualTestContext};
    let profile = Profile::new("w45-handoff");
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |viewer, cx| {
                viewer.type_bookmark_title("Kept", window, cx)
            });
        })
        .unwrap();
    let version = String::from("0.2.1");
    cx.update(|cx| {
        test_support::install_mock(
            StateSummary::Preserving {
                version: version.clone(),
            },
            cx,
        )
    });
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
    let bookmarks = |cx: &App| {
        shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .metadata()
            .bookmarks
            .clone()
            .unwrap()
    };
    let kept = cx.read(bookmarks);
    assert_eq!(kept[0]["title"], "Kept");
    let mut other = VisualTestContext::from_window(handle.window(), cx);
    other.update(|window, cx| window.draw(cx).clear(cx));
    let first = other.debug_bounds("bookmark-row-0").unwrap().center();
    let second = other.debug_bounds("bookmark-row-1").unwrap().center();
    // Start a drag before release. Its drop callback runs only after the handoff.
    other.simulate_mouse_down(first, Left, Modifiers::none());
    other.simulate_mouse_move(second, Left, Modifiers::none());
    let mut final_write = cx.update(|cx| {
        test_support::set_state(StateSummary::Exiting { version }, cx);
        finish_update_restart(cx);
        preserve(cx)
    });
    cx.run_until_parked();
    assert!(futures::FutureExt::now_or_never(&mut final_write).is_none());
    other.simulate_mouse_up(second, Left, Modifiers::none());
    other.run_until_parked();
    assert_eq!(cx.read(bookmarks), kept, "drop");
    other.simulate_click(first, Modifiers::none());
    other.run_until_parked();
    for key in ["f2", "insert", "delete"] {
        cx.simulate_keystrokes(handle.window(), key);
        cx.run_until_parked();
        assert!(
            !cx.read(|cx| viewer.read(cx).is_typing_bookmark_title()),
            "{key}"
        );
        assert_eq!(cx.read(bookmarks), kept, "{key}");
    }
    other.simulate_mouse_down(first, Left, Modifiers::none());
    other.simulate_mouse_move(second, Left, Modifiers::none());
    other.simulate_mouse_up(second, Left, Modifiers::none());
    other.run_until_parked();
    assert_eq!(cx.read(bookmarks), kept, "drag");
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(final_write));
}

#[gpui::test]
fn a_stroke_in_the_other_window_postpones_handoff_until_release(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{Action, Origin};
    use gpui::{Modifiers, MouseButton::Left, VisualTestContext, point, px, size};
    let profile = Profile::new("w45-ink");
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    let mut other = VisualTestContext::from_window(handle.window(), cx);
    other.simulate_resize(size(px(1280.), px(800.)));
    other.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(Action::Draw, Origin::Toolbar, window, cx)
        });
    });
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
    let ink = |cx: &App| {
        shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .filter(|e| e.fields.get("tool").is_some_and(|tool| tool == "draw"))
            .count()
    };
    let start = point(px(620.), px(390.));
    let end = point(px(690.), px(450.));
    other.simulate_mouse_down(start, Left, Modifiers::none());
    other.simulate_mouse_move(end, Left, Modifiers::none());
    assert_eq!(cx.read(ink), 0);
    let may_install = cx.update(restart_keeps_all);
    other.simulate_mouse_up(end, Left, Modifiers::none());
    other.run_until_parked();
    assert_eq!(cx.read(ink), 1, "the admitted stroke must finish");
    assert!(
        !may_install,
        "the proof missed the stroke still being drawn"
    );
    cx.update(clear_update_restart);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
}

#[gpui::test]
fn scan_choices_in_the_other_window_stop_at_handoff(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, VisualTestContext};
    let profile = Profile::new("w45-scan");
    cx.update(|cx| cx.set_reduce_motion(true));
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    let mut other = VisualTestContext::from_window(handle.window(), cx);
    open_scan(&mut other, &shared, &viewer);
    let click = |other: &mut VisualTestContext, id: &'static str| {
        other.run_until_parked();
        other.update(|window, cx| window.draw(cx).clear(cx));
        let at = other
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id}"))
            .center();
        other.simulate_click(at, Modifiers::none());
        other.run_until_parked();
    };
    let choices = |cx: &App| {
        let options = &shared.read(cx).scan.options;
        (options.crop, options.match_page_size)
    };
    click(&mut other, "scan-advanced-trigger");
    let before = cx.read(choices);
    click(&mut other, "scan-doc-match-size");
    let kept = cx.read(choices);
    assert_ne!(before, kept);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
    let mut final_write = cx.update(|cx| {
        finish_update_restart(cx);
        preserve(cx)
    });
    cx.run_until_parked();
    assert!(futures::FutureExt::now_or_never(&mut final_write).is_none());
    for id in ["scan-doc-crop", "scan-doc-match-size", "scan-cleanup"] {
        click(&mut other, id);
        assert_eq!(cx.read(choices), kept, "{id}");
    }
    shared.update(cx, |doc, cx| {
        assert!(doc.scan.can_undo());
        doc.step_scan(1, false, cx);
        assert!(
            doc.scan.can_undo(),
            "undo must leave the last choice in place"
        );
        doc.edit_scan(1, |options| options.crop = !options.crop, cx);
        assert!(doc.scan.run.is_none() && !doc.scan.has_queued_run());
        assert_eq!(
            doc.start_scan_run(None, [PAGE].into(), viewer.downgrade(), None, cx),
            Err("updates.restartingStatus")
        );
    });
    assert_eq!(cx.read(choices), kept);
    settle(&writes, &profile.checkpoints, cx);
    assert!(futures::executor::block_on(final_write));
}

fn open_scan(
    other: &mut gpui::VisualTestContext,
    shared: &Entity<SharedDocument>,
    viewer: &Entity<Viewer>,
) {
    use crate::scan::review::{Ended, LoadState};
    use gpui::{px, size};
    other.simulate_resize(size(px(1440.), px(1600.)));
    other.update(|window, cx| {
        shared.update(cx, |doc, _| {
            doc.scan.load_state = LoadState::Loaded;
            let basis = doc.scan_basis().unwrap().0;
            let serial = doc.scan.begin(basis, 1).serial;
            assert!(doc.scan.settle(serial, Err(Ended::Stopped)));
        });
        viewer.update(cx, |v, cx| v.toggle_scan(window, cx));
    });
}

#[gpui::test]
fn a_crop_in_the_other_window_must_finish_before_restart(cx: &mut gpui::TestAppContext) {
    crop_during_restart("w45-crop", None, cx);
}

#[gpui::test]
fn losing_the_crop_drag_in_the_other_window_releases_restart(cx: &mut gpui::TestAppContext) {
    crop_during_restart(
        "w45-crop-lost",
        Some(|other| {
            other.update(|window, cx| window.draw(cx).clear(cx));
            other.simulate_mouse_move(
                gpui::point(gpui::px(550.), gpui::px(380.)),
                None,
                gpui::Modifiers::none(),
            );
        }),
        cx,
    );
}

#[gpui::test]
fn deactivating_the_other_window_releases_a_crop_drag(cx: &mut gpui::TestAppContext) {
    crop_during_restart("w45-crop-blur", Some(|other| other.deactivate_window()), cx);
}

fn crop_during_restart(
    name: &str,
    lose_capture: Option<fn(&mut gpui::VisualTestContext)>,
    cx: &mut gpui::TestAppContext,
) {
    use crate::scan::settings::Half;
    use gpui::VisualTestContext;
    let profile = Profile::new(name);
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    let mut other = VisualTestContext::from_window(handle.window(), cx);
    open_scan(&mut other, &shared, &viewer);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
    other.update(|window, _| window.activate_window());
    other.run_until_parked();
    viewer.update(cx, |v, cx| v.drag_test_crop(cx));
    let during = cx.update(restart_keeps_all);
    if let Some(lose) = lose_capture {
        lose(&mut other);
        assert!(
            cx.update(restart_keeps_all),
            "lost release still holds restart"
        );
    }
    other.update(|window, cx| viewer.update(cx, |v, cx| v.release_test_crop(window, cx)));
    let page = cx.read(|cx| shared.read(cx).scan.options.page(1));
    let edge = page.manual_content_boxes.get(Half::Full);
    if lose_capture.is_some() {
        assert!(edge.is_none(), "a late release committed a cancelled drag");
    } else {
        assert!((edge.unwrap().x_normalized - 0.18).abs() < 1e-3);
    }
    assert!(!during, "restart missed the crop being dragged");
    assert_eq!(
        cx.update(restart_keeps_all),
        lose_capture.is_some(),
        "a completed crop needs a fresh flush"
    );
    cx.update(clear_update_restart);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
}

/// The worker can start the successor itself before returning its result to the UI.
#[gpui::test]
fn a_successor_launch_refuses_ink_until_it_fails(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{Action, Origin};
    use gpui::{Modifiers, MouseButton::Left, VisualTestContext, point, px, size};

    let profile = Profile::new("successor-ink");
    let (writes, shared, handle, viewer) = two_windows(&profile, cx);
    let mut other = VisualTestContext::from_window(handle.window(), cx);
    other.simulate_resize(size(px(1280.), px(800.)));
    other.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(Action::Draw, Origin::Toolbar, window, cx)
        });
    });
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));

    let draw = |other: &mut VisualTestContext| {
        other.simulate_mouse_down(point(px(620.), px(390.)), Left, Modifiers::none());
        let end = point(px(690.), px(450.));
        other.simulate_mouse_move(end, Left, Modifiers::none());
        other.simulate_mouse_up(end, Left, Modifiers::none());
        other.run_until_parked();
    };
    let strokes = |cx: &App| {
        shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .filter(|e| e.fields.get("tool").is_some_and(|tool| tool == "draw"))
            .count()
    };

    assert!(cx.update(restart_keeps_all));
    cx.update(seal_update_restart);
    draw(&mut other);
    assert_eq!(cx.read(strokes), 0, "ink entered after permitting launch");
    // A failed launch clears the pending restart. The same tool works again.
    cx.update(clear_update_restart);
    draw(&mut other);
    assert_eq!(cx.read(strokes), 1);

    // Once the successor is running, late cleanup cannot undo the exit.
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    assert!(cx.update(restart_keeps_all));
    cx.update(seal_update_restart);
    cx.update(finish_update_restart);
    cx.update(clear_update_restart);
    draw(&mut other);
    assert_eq!(cx.read(strokes), 1);
}

/// Quit and an update restart never leave conflicting prompts or unseal a running launch.
#[gpui::test]
fn quit_and_update_restart_do_not_step_on_each_other(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{self, StateSummary, test_support};
    use crate::workspace::attention;

    let profile = Profile::new("quit-and-update-restart");
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (shared, seed) = profile.changed("unsaved.pdf", cx);
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let (handle, viewer) = only_viewer(cx);
    let window_id = handle.window().window_id();

    // 1. Quit during a postponed restart cancels the held restart and shows the Quit question.
    cx.update(|cx| {
        test_support::install_mock(
            StateSummary::Held {
                version: "0.2.1".into(),
                refusal: false,
            },
            cx,
        );
        assert!(open_updates_dialog(cx));
        present_restart_held(cx);
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer.read(cx).updates_dialog_open()));
    assert!(cx.read(|cx| attention::testing::attention_active_for(window_id, cx)));

    cx.update(quit);
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!update::held(cx));
        assert_eq!(
            test_support::summary(cx),
            StateSummary::Ready {
                version: "0.2.1".into()
            }
        );
        assert!(!viewer.read(cx).updates_dialog_open());
        assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close"));
        assert!(is_quitting(cx));
        assert!(attention::testing::attention_active_for(window_id, cx));
        assert!(cx.global::<Session>().edit_access.allowed());
    });

    // 2. An update restart attempted while the Quit question is open is postponed without
    //    disturbing the Quit question.
    let held_by_quit = ask_restart(cx);
    cx.run_until_parked();
    assert_eq!(held_by_quit.get(), Some(false));
    cx.read(|cx| {
        assert!(is_quitting(cx));
        assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close"));
    });

    // Cancelling Quit leaves the unsaved document editable and restartable again.
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!is_quitting(cx));
        assert_eq!(viewer.read(cx).dialog_kind(), None);
        assert!(shared.read(cx).dirty());
        assert!(can_restart(cx));
    });

    // 3. Once the successor launch is sealed, Quit cannot open a prompt or unseal editing;
    //    if launch fails and clears the restart, editing and Quit work again.
    let (writes, _, seal_handle, seal_viewer) = two_windows(&profile, cx);
    let ready = ask_restart(cx);
    settle(&writes, &profile.checkpoints, cx);
    assert_eq!(ready.get(), Some(true));
    cx.update(|cx| {
        test_support::set_state(
            StateSummary::Exiting {
                version: "0.2.1".into(),
            },
            cx,
        );
        seal_update_restart(cx);
    });
    cx.update(quit);
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!cx.global::<Session>().edit_access.allowed());
        assert!(!is_quitting(cx));
        assert_eq!(seal_viewer.read(cx).dialog_kind(), None);
    });

    cx.update(|cx| {
        clear_update_restart(cx);
        test_support::set_state(
            StateSummary::Ready {
                version: "0.2.1".into(),
            },
            cx,
        );
        // Drop the writer so Quit asks on the dirty document again.
        cx.global_mut::<Session>().writer = None;
    });
    assert!(cx.read(|cx| cx.global::<Session>().edit_access.allowed()));
    cx.update(quit);
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(is_quitting(cx));
        assert!(seal_viewer.read(cx).dialog_kind() == Some("confirm-close") || dialogs(cx) == 1);
    });
    cx.simulate_keystrokes(seal_handle.window(), "escape");
    cx.run_until_parked();
    std::fs::remove_dir_all(&profile.root).unwrap();
}
