//! Which open document a file belongs to: the one that opened or last saved exactly this version of it.
//! What another document or program wrote there since is a document of its own.
use super::*;
use crate::store::witness;
use gpui::TestAppContext;
use std::path::PathBuf;

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

/// A window with a tab for each of `names`, written with contents of different lengths. Their
/// documents have a store, so a Save is a real one.
fn window_with(
    root: &Path,
    names: &[&str],
    cx: &mut TestAppContext,
) -> (WorkspaceHandle, Vec<Entity<SharedDocument>>) {
    let documents = cx.update(|cx| {
        let options = test_session(cx);
        let store = Store::open(&root.join("store")).unwrap();
        let mut seeds = Vec::new();
        let mut documents = Vec::new();
        for name in names {
            let path = root.join(name);
            std::fs::write(&path, format!("%PDF-1.4\n%{name}\n")).unwrap();
            let revision = crate::engine::file_revision(&path).unwrap();
            let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), PAGE);
            let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
            edits.import(vec![], &revision).unwrap();
            let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
            register(&shared, cx);
            let mut seed = Seed::opened(Ok(opened));
            seed.tab.shared = Some(shared.clone());
            seeds.push(seed);
            documents.push(shared);
        }
        window::open(options, seeds, None, cx);
        documents
    });
    cx.run_until_parked();
    (cx.read(|cx| workspaces(cx)[0]), documents)
}

/// Save As over what is at `target` now, which the reader approved.
fn save_over(document: &Entity<SharedDocument>, target: &Path, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let ticket = document
            .update(cx, |doc, cx| {
                let intent = document::FailedSave::SaveAs {
                    path: target.to_owned(),
                    fact: witness::choice(target).unwrap(),
                };
                let revision = crate::engine::file_revision(&doc.destination()).unwrap();
                doc.begin_save(intent, &revision, [PAGE].into(), cx)
            })
            .unwrap()
            .unwrap();
        let done = ticket.run();
        // The tab reopens this reader instead of starting the engine.
        let _reader = (cx.global::<Session>().readers).inert_pdf(target.to_owned(), PAGE);
        document.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
    });
    cx.run_until_parked();
}

fn add_note(document: &Entity<SharedDocument>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        document.update(cx, |doc, cx| {
            let mut edits = doc.edits.clone().unwrap();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
            note.text = "Unsaved".into();
            edits.accept_sticky(note).unwrap();
            doc.set_edits("tab", edits, cx);
        })
    });
    cx.run_until_parked();
}

fn tabs(handle: WorkspaceHandle, cx: &mut TestAppContext) -> usize {
    handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap()
}

/// Brings each tab of `document` to the front of its pane.
fn show(handle: WorkspaceHandle, document: &Entity<SharedDocument>, cx: &mut TestAppContext) {
    handle
        .update(cx, |w, window, cx| {
            let found: Vec<_> = (w.agent_tabs().1.into_iter())
                .filter(|tab| tab.3.read(cx).shared() == Some(document))
                .map(|tab| tab.0.clone())
                .collect();
            assert!(!found.is_empty());
            for tab in found {
                assert!(w.activate_tab(&tab, window, cx));
            }
        })
        .unwrap();
    cx.run_until_parked();
}

fn scratch(name: &str) -> PathBuf {
    crate::store::testing::scratch(name)
}

#[gpui::test]
fn a_file_another_tab_saved_over_opens_with_the_new_content(cx: &mut TestAppContext) {
    let root = scratch("saved-over-by-another-tab");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["first.pdf", "other.pdf"], cx);
    let [old, new] = &documents[..] else {
        unreachable!()
    };
    save_over(old, &book, cx);
    save_over(new, &book, cx);
    assert_eq!(
        std::fs::read(&book).unwrap(),
        std::fs::read(root.join("other.pdf")).unwrap()
    );
    show(handle, old, cx);
    present_path(&book, None, cx);
    assert!(
        front_document(handle, cx).1 == *new,
        "the old book is in front, and the file has other content"
    );
    assert_eq!(tabs(handle, cx), 2, "each document has its one tab");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn the_disk_version_beside_unsaved_edits_is_the_one_on_the_disk_now(cx: &mut TestAppContext) {
    let root = scratch("disk-version-of-a-dirty-split");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf"], cx);
    let edited = &documents[0];
    add_note(edited, cx);
    let (left, _) = front_document(handle, cx);
    let direction = super::super::super::layout::Direction::Right;
    let right = handle
        .update(cx, |w, window, cx| {
            w.split_open_files_for_test(&left, direction, vec![book.clone()], window, cx)
        })
        .unwrap()
        .unwrap();
    let target = crate::application::OpenTarget {
        window: handle,
        pane: right,
    };
    present_path(&book, Some(target), cx);
    assert!(front_document(handle, cx).1 == *edited);
    present_path(&book, None, cx);
    let (_, earlier) = front_document(handle, cx);
    assert!(earlier != *edited, "the disk version has its own document");

    // The same file with other content: neither document is this version. Both panes show the
    // edits again, so this is another request for the disk version.
    std::fs::write(&book, b"%PDF-1.4\n%another program wrote this\n").unwrap();
    show(handle, edited, cx);
    present_path(&book, None, cx);
    let (_, now) = front_document(handle, cx);
    assert!(now != earlier, "an older version of the file is in front");
    assert!(now != *edited);
    cx.read(|cx| assert!(edited.read(cx).dirty(), "the edits stay"));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_file_changed_in_place_opens_fresh_and_an_unchanged_one_does_not(cx: &mut TestAppContext) {
    let root = scratch("changed-in-place");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    let first = &documents[0];
    present_path(&book, None, cx);
    assert!(front_document(handle, cx).1 == *first);
    assert_eq!(tabs(handle, cx), 2);

    std::fs::write(&book, b"%PDF-1.4\n%another program wrote this\n").unwrap();
    present_path(&book, None, cx);
    let (_, fresh) = front_document(handle, cx);
    assert!(fresh != *first, "the tab shows the content of before");
    assert_eq!(tabs(handle, cx), 3);
    show(handle, first, cx);
    present_path(&book, None, cx);
    assert!(front_document(handle, cx).1 == fresh);
    assert_eq!(tabs(handle, cx), 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_saved_file_comes_back_to_its_tab_under_every_name(cx: &mut TestAppContext) {
    let root = scratch("saved-file-under-every-name");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["first.pdf", "other.pdf"], cx);
    let [saved, other] = &documents[..] else {
        unreachable!()
    };
    save_over(saved, &book, cx);
    let mut names = vec![book.clone(), root.join(".").join("book.pdf")];
    let alias = root.join("alias.pdf");
    std::fs::hard_link(&book, &alias).unwrap();
    names.push(alias);
    #[cfg(unix)]
    {
        let link = root.join("link.pdf");
        std::os::unix::fs::symlink(&book, &link).unwrap();
        names.push(link);
    }
    let capital = root.join("BOOK.PDF");
    if capital.exists() {
        names.push(capital);
    }
    for name in names {
        show(handle, other, cx);
        present_path(&name, None, cx);
        assert!(front_document(handle, cx).1 == *saved, "{name:?}");
    }
    let moved = root.join("moved.pdf");
    std::fs::rename(&book, &moved).unwrap();
    show(handle, other, cx);
    present_path(&moved, None, cx);
    assert!(front_document(handle, cx).1 == *saved, "a renamed file");
    assert_eq!(tabs(handle, cx), 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn only_the_window_that_shows_this_version_comes_to_the_front(cx: &mut TestAppContext) {
    let root = scratch("version-in-another-window");
    let book = root.join("book.pdf");
    let (_, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    let first = &documents[0];
    let second = cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![], None, cx);
        front(cx).unwrap()
    });
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            workspaces(cx)
                .into_iter()
                .map(|handle| {
                    let (_, tabs) = handle.read(cx).unwrap().agent_tabs();
                    let of_file = tabs.iter().filter(|tab| {
                        (tab.3.read(cx).shared())
                            .is_some_and(|doc| doc.read(cx).destination().ends_with("book.pdf"))
                    });
                    of_file.count()
                })
                .sum::<usize>()
        })
    };
    present_path(&book, None, cx);
    assert_eq!(shown(cx), 1, "the other window has the file open");

    std::fs::write(&book, b"%PDF-1.4\n%another program wrote this\n").unwrap();
    present_path(&book, None, cx);
    assert_eq!(shown(cx), 2, "the new content has a tab of its own");
    let fresh = cx.read(|cx| {
        documents_of(second, cx)
            .into_iter()
            .chain(workspaces(cx).into_iter().flat_map(|w| documents_of(w, cx)))
            .find(|doc| doc != first && doc.read(cx).destination().ends_with("book.pdf"))
    });
    assert!(fresh.is_some());
    std::fs::remove_dir_all(root).unwrap();
}

fn documents_of(handle: WorkspaceHandle, cx: &App) -> Vec<Entity<SharedDocument>> {
    let (_, tabs) = handle.read(cx).unwrap().agent_tabs();
    (tabs.iter())
        .filter_map(|tab| tab.3.read(cx).shared().cloned())
        .collect()
}

/// A sleeping tab reads its file again when it wakes. If the file changed, it joins the document that
/// already has the new version.
#[gpui::test]
fn a_tab_that_wakes_to_a_changed_file_joins_its_open_document(cx: &mut TestAppContext) {
    let root = scratch("woken-to-a-changed-file");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    show(handle, &documents[1], cx);
    let sleeping = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    assert!(sleeping.update(cx, |viewer, cx| viewer.release_cold(cx)));
    std::fs::write(&book, b"%PDF-1.4\n%another program wrote this\n").unwrap();
    present_path(&book, None, cx);
    let (_, fresh) = front_document(handle, cx);
    assert!(fresh != documents[0]);
    cx.update(|cx| {
        let _reader = cx.global::<Session>().readers.inert_pdf(book.clone(), PAGE);
        let _ = handle.update(cx, |w, window, cx| {
            let id = w.agent_tabs().1[0].0.clone();
            assert!(w.activate_tab(&id, window, cx));
        });
    });
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.read(|cx| sleeping.read(cx).opened_ok()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cx.read(|cx| {
        assert!(sleeping.read(cx).shared() == Some(&fresh));
        assert_eq!(fresh.read(cx).views(), 2);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// Writes other bytes of the same length into the file itself and puts its time back, as a sync program can.
fn rewrite_unseen(path: &Path) {
    let length = std::fs::metadata(path).unwrap().len();
    let before = witness::path_fact(path).unwrap();
    let time = std::fs::metadata(path).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(path).unwrap();
    *bytes.last_mut().unwrap() = b' ';
    std::fs::write(path, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    assert_eq!(std::fs::metadata(path).unwrap().len(), length);
    assert_eq!(witness::path_fact(path).unwrap(), before);
}

/// Size, time and file number do not tell this change, only the time of the last change does, and on a
/// volume with a coarse clock not even that. The new pages must show either way.
#[gpui::test]
fn a_change_that_keeps_size_and_time_is_never_hidden(cx: &mut TestAppContext) {
    for coarse in [false, true] {
        let root = scratch("changed-with-its-time-kept");
        let book = root.join("book.pdf");
        if coarse {
            crate::store::drill::testing::stop_clock();
        }
        let (handle, _documents) = window_with(&root, &["book.pdf"], cx);
        let pages = |cx: &mut TestAppContext| {
            handle
                .update(cx, |w, _, cx| {
                    let viewer = w.active_viewer().unwrap();
                    viewer.read(cx).agent_tab(cx).page_count
                })
                .unwrap()
        };
        assert_eq!(pages(cx), Some(1));
        rewrite_unseen(&book);
        cx.update(|cx| {
            let readers = &cx.global::<Session>().readers;
            let opened = readers.inert_pdf_pages(book.clone(), vec![PAGE; 2]);
            present(opened, false, cx);
        });
        cx.run_until_parked();
        let shown = pages(cx);
        crate::store::drill::testing::clear();
        assert_eq!(
            shown,
            Some(2),
            "coarse clock: {coarse}: the old pages are in front"
        );
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
}
