//! Which open document a file belongs to: the one that opened or last saved exactly this version of it.
//! What another document or program wrote there since is a document of its own.
use super::*;
use crate::store::{drill::testing as drill, witness};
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
            // As the app does when a file opens.
            edits.remember_content(u64::MAX);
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
    drill::let_time_pass();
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
    drill::let_time_pass();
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
    drill::let_time_pass();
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
    drill::let_time_pass();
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
    drill::let_time_pass();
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
    drill::let_time_pass();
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
            drill::stop_clock_now();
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
        drill::clear();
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

fn active(handle: WorkspaceHandle, cx: &mut TestAppContext) -> Entity<crate::viewport::Viewer> {
    handle
        .update(cx, |w, _, _| w.active_viewer().unwrap().clone())
        .unwrap()
}

/// Presents `path` as a file that has `pages` pages now.
fn present_pages(path: &Path, pages: usize, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let readers = &cx.global::<Session>().readers;
        let opened = readers.inert_pdf_pages(path.to_owned(), vec![PAGE; pages]);
        present(opened, false, cx);
    });
    cx.run_until_parked();
}

/// A file read anew can have fewer pages. The tab says so, stays at the nearest page and keeps nothing that
/// belonged to the pages of before.
#[gpui::test]
fn a_file_read_anew_keeps_the_place_but_nothing_of_the_old_pages(cx: &mut TestAppContext) {
    let root = scratch("read-anew-with-fewer-pages");
    let book = root.join("book.pdf");
    let (handle, _) = window_with(&root, &["book.pdf"], cx);
    present_pages(&book, 5, cx);
    let tab = active(handle, cx);
    let before = front_document(handle, cx).1;
    let place = |cx: &mut TestAppContext| cx.read(|cx| tab.read(cx).place_and_notice_for_test());
    let go = |cx: &mut TestAppContext| {
        tab.update(cx, |tab, cx| {
            tab.go_and_select_for_test(4);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(place(cx), (4, 1, None));
    };
    handle
        .update(cx, |_, window, cx| {
            tab.update(cx, |tab, cx| tab.search_for_test("word", window, cx))
        })
        .unwrap();
    go(cx);

    present_pages(&book, 5, cx);
    let searched = cx.read(|cx| tab.read(cx).searched_for_test());
    assert_eq!(searched, Some(("word".into(), true)), "searched again");
    assert_eq!(place(cx), (4, 0, None), "the same place, nothing selected");
    let again = front_document(handle, cx).1;
    assert!(again != before, "no undo history of the old pages");

    go(cx);
    present_pages(&book, 2, cx);
    let said = Some("errors.file.fewerPages".to_owned());
    assert_eq!(place(cx), (2, 0, said));
    assert_eq!(tabs(handle, cx), 1);
    std::fs::remove_dir_all(root).unwrap();
}

/// Two panes show the file. Both read it anew, and share one document again.
#[gpui::test]
fn every_tab_of_the_file_shows_what_was_read_anew(cx: &mut TestAppContext) {
    let root = scratch("read-anew-in-two-panes");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf"], cx);
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx)
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(documents[0].read(cx).views(), 2));
    rewrite_unseen(&book);
    present_pages(&book, 3, cx);
    let shown = cx.read(|cx| {
        (handle.read(cx).unwrap().agent_tabs().1.iter())
            .map(|tab| {
                let viewer = tab.3.read(cx);
                let pages = viewer.agent_tab(cx).page_count;
                (pages, viewer.shared().unwrap().entity_id())
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[0], shown[1]);
    assert_eq!(shown[0].0, Some(3));
    std::fs::remove_dir_all(root).unwrap();
}

/// A sleeping tab whose file changed without a trace reads it anew when it wakes.
#[gpui::test]
fn a_tab_that_wakes_to_an_unseen_change_starts_afresh(cx: &mut TestAppContext) {
    let root = scratch("woken-to-an-unseen-change");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    show(handle, &documents[1], cx);
    let sleeping = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    assert!(sleeping.update(cx, |viewer, cx| viewer.release_cold(cx)));
    rewrite_unseen(&book);
    present_pages(&book, 2, cx);
    cx.read(|cx| {
        let tab = sleeping.read(cx);
        assert_eq!(tab.agent_tab(cx).page_count, Some(2));
        assert!(tab.shared() != Some(&documents[0]));
    });
    assert_eq!(tabs(handle, cx), 2);
    std::fs::remove_dir_all(root).unwrap();
}

/// Two panes show `book.pdf` and one of its tabs sleeps behind another. `change` happens to the document and
/// its file, then the tab wakes, in its window or in another one. Tells whether it still shows its document.
fn wakes_to_its_document(
    is_moved: bool,
    change: impl FnOnce(&Entity<SharedDocument>, &Path, &mut TestAppContext),
    cx: &mut TestAppContext,
) -> bool {
    let root = scratch("linked-tab-wakes");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    let own = &documents[0];
    show(handle, own, cx);
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx)
        })
        .unwrap();
    cx.run_until_parked();
    show(handle, &documents[1], cx);
    let (id, sleeping) = cx.read(|cx| {
        assert_eq!(own.read(cx).views(), 2);
        let tab = &handle.read(cx).unwrap().agent_tabs().1[0];
        assert!(tab.3.read(cx).shared() == Some(own));
        (tab.0.clone(), tab.3.clone())
    });
    assert!(sleeping.update(cx, |viewer, cx| viewer.release_cold(cx)));
    change(own, &book, cx);
    assert!(cx.read(|cx| sleeping.read(cx).is_cold()), "it slept on");
    let _reader = cx.update(|cx| {
        let readers = &cx.global::<Session>().readers;
        readers.inert_pdf_pages(book.clone(), vec![PAGE; 2])
    });
    let woken = handle.update(cx, |w, window, cx| {
        if is_moved {
            w.transfer(&id, window::Target::NewWindow, window, cx);
        } else {
            assert!(w.activate_tab(&id, window, cx));
        }
    });
    woken.unwrap();
    cx.run_until_parked();
    let windows = cx.read(workspaces);
    assert_eq!(windows.len(), 1 + usize::from(is_moved));
    let woken = match windows.iter().find(|it| **it != handle) {
        Some(other) => active(*other, cx),
        None => sleeping,
    };
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.read(|cx| woken.read(cx).opened_ok()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let is_own = cx.read(|cx| {
        assert!(
            own.read(cx).views() >= 1,
            "the linked tab keeps its document"
        );
        woken.read(cx).shared().expect("the tab opened") == own
    });
    for window in windows {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }
    cx.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
    is_own
}

fn write_as_another_program(path: &Path) {
    std::fs::write(path, b"%PDF-1.4\n%another program wrote this\n").unwrap();
}

/// The version of a document is what it opened or last saved. A sleeping tab follows its linked tab to that
/// version, and to no other: the notes and the undo history would stand on foreign pages.
#[gpui::test]
fn a_waking_tab_follows_a_save_of_its_linked_tab_but_no_other_program(cx: &mut TestAppContext) {
    for is_moved in [false, true] {
        for passes in [false, true] {
            if passes {
                drill::let_time_pass();
            }
            let case = format!("moved {is_moved}, time passes {passes}");
            let saved = |own: &Entity<SharedDocument>, book: &Path, cx: &mut TestAppContext| {
                save_over(own, book, cx);
            };
            assert!(wakes_to_its_document(is_moved, saved, cx), "{case}: saved");
            let replaced = |own: &Entity<SharedDocument>, book: &Path, cx: &mut TestAppContext| {
                save_over(own, book, cx);
                write_as_another_program(book);
            };
            assert!(
                !wakes_to_its_document(is_moved, replaced, cx),
                "{case}: saved, then replaced"
            );
            let rewritten = |own: &Entity<SharedDocument>, book: &Path, cx: &mut TestAppContext| {
                save_over(own, book, cx);
                rewrite_unseen(book);
            };
            assert!(
                !wakes_to_its_document(is_moved, rewritten, cx),
                "{case}: saved, then rewritten"
            );
            drill::clear();
        }
    }
}

#[gpui::test]
fn a_waking_tab_keeps_the_edits_of_its_linked_tab_only_on_the_same_bytes(cx: &mut TestAppContext) {
    for is_moved in [false, true] {
        let edited = |own: &Entity<SharedDocument>, _: &Path, cx: &mut TestAppContext| {
            add_note(own, cx);
        };
        assert!(
            wakes_to_its_document(is_moved, edited, cx),
            "edited, moved {is_moved}"
        );
        let rewritten = |own: &Entity<SharedDocument>, book: &Path, cx: &mut TestAppContext| {
            add_note(own, cx);
            rewrite_unseen(book);
        };
        assert!(
            !wakes_to_its_document(is_moved, rewritten, cx),
            "rewritten, moved {is_moved}"
        );
        let replaced = |_: &Entity<SharedDocument>, book: &Path, _: &mut TestAppContext| {
            write_as_another_program(book);
        };
        assert!(
            !wakes_to_its_document(is_moved, replaced, cx),
            "replaced, moved {is_moved}"
        );
    }
}

/// Edits win over a file that changed without a trace: they stay in their tab, the file opens beside it,
/// and a Save does not write over it.
#[gpui::test]
fn edits_are_never_read_over(cx: &mut TestAppContext) {
    let root = scratch("edits-over-an-unseen-change");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf"], cx);
    let edited = &documents[0];
    add_note(edited, cx);
    present_path(&book, None, cx);
    assert!(front_document(handle, cx).1 == *edited, "the same bytes");
    assert_eq!(tabs(handle, cx), 1);

    rewrite_unseen(&book);
    let foreign = std::fs::read(&book).unwrap();
    present_path(&book, None, cx);
    assert!(front_document(handle, cx).1 != *edited);
    assert_eq!(tabs(handle, cx), 2);
    let saved = cx.update(|cx| {
        assert!(edited.read(cx).dirty());
        let ticket = edited.update(cx, |doc, cx| {
            let revision = crate::engine::file_revision(&book).unwrap();
            doc.begin_save(document::FailedSave::Save, &revision, [PAGE].into(), cx)
        });
        let done = ticket.unwrap().unwrap().run();
        edited.update(cx, |doc, cx| doc.finish_save(done, cx).is_ok())
    });
    assert!(!saved, "a Save asks first");
    assert_eq!(std::fs::read(&book).unwrap(), foreign);
    std::fs::remove_dir_all(root).unwrap();
}

/// An edited `book.pdf` whose file is chosen again, held where the comparison of its bytes begins. The
/// counter tells the steps read.
#[allow(clippy::type_complexity)]
fn held_comparison(
    root: &Path,
    cx: &mut TestAppContext,
) -> (
    WorkspaceHandle,
    Vec<Entity<SharedDocument>>,
    futures::channel::oneshot::Sender<Result<(), Error>>,
    std::rc::Rc<std::cell::Cell<usize>>,
) {
    let (handle, documents) = window_with(root, &["book.pdf", "other.pdf"], cx);
    add_note(&documents[0], cx);
    show(handle, &documents[1], cx);
    let steps = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = steps.clone();
    drill::on("compare-step", move || {
        counted.set(counted.get() + 1);
        Ok(())
    });
    let gate = cx.read(|cx| {
        // The first gate would hold this open itself.
        cx.global::<Session>().readers.push_open_gate()
    });
    present_path(&root.join("book.pdf"), None, cx);
    (handle, documents, gate, steps)
}

#[gpui::test]
fn a_comparison_holds_no_window_and_keeps_the_edits_made_meanwhile(cx: &mut TestAppContext) {
    let root = scratch("edits-during-a-comparison");
    let (handle, documents, gate, steps) = held_comparison(&root, cx);
    let [edited, other] = &documents[..] else {
        unreachable!()
    };
    assert!(front_document(handle, cx).1 == *other);
    show(handle, edited, cx);
    add_note(edited, cx);
    let edits = |cx: &mut TestAppContext| {
        cx.read(|cx| edited.read(cx).edits.as_ref().unwrap().generation())
    };
    let made = edits(cx);
    show(handle, other, cx);
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(steps.get(), 1);
    assert!(front_document(handle, cx).1 == *edited);
    assert_eq!(tabs(handle, cx), 2);
    assert_eq!(edits(cx), made, "every edit stays");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_comparison_can_be_cancelled(cx: &mut TestAppContext) {
    let root = scratch("cancelled-comparison");
    let (handle, documents, gate, steps) = held_comparison(&root, cx);
    let cancel = |cx: &TestAppContext| {
        cx.read(|cx| {
            let toasts = toasts_of(handle, cx).unwrap();
            let host = toasts.read(cx);
            let id = (host.ids().into_iter()).find(|id| id.starts_with("compare-"))?;
            let item = host.item_for_test(&id)?;
            assert_eq!(item.title, "Opening book.pdf...");
            Some(item.actions[0].on_click.clone())
        })
    };
    assert!(cancel(cx).is_none(), "a quick comparison needs no notice");
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let cancel_now = cancel(cx).expect("a long one offers Cancel");
    handle
        .update(cx, |_, window, cx| cancel_now(window, cx))
        .unwrap();
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert!(cancel(cx).is_none());
    assert_eq!(steps.get(), 0, "nothing was read");
    assert!(front_document(handle, cx).1 == documents[1]);
    assert_eq!(tabs(handle, cx), 2, "nothing opened");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn closing_the_tab_ends_its_comparison(cx: &mut TestAppContext) {
    let root = scratch("closed-during-a-comparison");
    let (handle, documents, gate, steps) = held_comparison(&root, cx);
    let closing = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    closing.update(cx, |viewer, cx| viewer.close_confirmed(cx));
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(steps.get(), 0, "nothing was read");
    let shown = front_document(handle, cx).1;
    assert!(!documents.contains(&shown), "the chosen file still opens");
    cx.read(|cx| assert!(!shown.read(cx).dirty()));
    std::fs::remove_dir_all(root).unwrap();
}

/// The new content cannot be read: the tab keeps its pages and says that they are those of before.
#[gpui::test]
fn a_tab_says_that_its_file_cannot_be_read_again(cx: &mut TestAppContext) {
    let root = scratch("cannot-be-read-again");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    show(handle, &documents[1], cx);
    std::fs::write(&book, b"").unwrap();
    cx.update(|cx| {
        crate::application::present_for_test(cx);
        crate::application::submit(vec![book.clone()], cx);
    });
    cx.executor().allow_parking();
    let place = |cx: &mut TestAppContext| {
        let tab = active(handle, cx);
        cx.read(|cx| tab.read(cx).place_and_notice_for_test())
    };
    // The file is probed on a thread of its own.
    for _ in 0..500 {
        cx.run_until_parked();
        if place(cx).2.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(front_document(handle, cx).1 == documents[0]);
    let said = Some("errors.file.noLongerReadable".to_owned());
    assert_eq!(place(cx), (1, 0, said));
    assert_eq!(tabs(handle, cx), 2);
    std::fs::remove_dir_all(root).unwrap();
}
