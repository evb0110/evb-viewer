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
    let mut bytes = std::fs::read(path).unwrap();
    *bytes.last_mut().unwrap() = b' ';
    write_unseen(path, &bytes);
}

/// The same with the bytes it has: now nothing but these tells that they did not change.
fn touch_unseen(path: &Path) {
    write_unseen(path, &std::fs::read(path).unwrap());
}

fn write_unseen(path: &Path, bytes: &[u8]) {
    // The clock of a volume moves in steps.
    std::thread::sleep(Duration::from_millis(20));
    let length = std::fs::metadata(path).unwrap().len();
    let before = witness::path_fact(path).unwrap();
    let time = std::fs::metadata(path).unwrap().modified().unwrap();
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

/// Edits win over a file that changed without a trace: they stay in their tab, the file opens beside it,
/// and a Save does not write over it.
#[gpui::test]
fn edits_are_never_read_over(cx: &mut TestAppContext) {
    drill::let_time_pass();
    let root = scratch("edits-over-an-unseen-change");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf"], cx);
    let edited = &documents[0];
    add_note(edited, cx);
    touch_unseen(&book);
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
    drill::let_time_pass();
    let (handle, documents) = window_with(root, &["book.pdf", "other.pdf"], cx);
    add_note(&documents[0], cx);
    touch_unseen(&root.join("book.pdf"));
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

type Click = std::rc::Rc<dyn Fn(&mut gpui::Window, &mut App)>;

/// Cancel in the notice about a running comparison of `book.pdf`.
fn cancel(handle: WorkspaceHandle, cx: &TestAppContext) -> Option<Click> {
    cx.read(|cx| {
        let toasts = toasts_of(handle, cx).unwrap();
        let host = toasts.read(cx);
        let id = (host.ids().into_iter()).find(|id| id.starts_with("compare-"))?;
        let item = host.item_for_test(&id)?;
        assert_eq!(item.title, "Opening book.pdf...");
        Some(item.actions[0].on_click.clone())
    })
}

fn cancel_comparison(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let windows = cx.read(workspaces);
    let shown = (windows.into_iter()).find_map(|window| Some((window, cancel(window, cx)?)));
    let (window, click) = shown.expect("a long comparison offers Cancel");
    window
        .update(cx, |_, window, cx| click(window, cx))
        .unwrap();
}

/// A restored tab waits for a Save of its file by another tab, and the reader does not. The tab gets no
/// document and keeps the record of its file.
#[gpui::test]
fn a_restored_tab_whose_comparison_is_cancelled_opens_nothing(cx: &mut TestAppContext) {
    let root = scratch("restored-and-cancelled");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["first.pdf"], cx);
    save_over(&documents[0], &book, cx);
    let ticket = cx.update(|cx| {
        documents[0].update(cx, |doc, cx| {
            let revision = crate::engine::file_revision(&book).unwrap();
            let intent = document::FailedSave::SaveAs {
                path: book.clone(),
                fact: witness::choice(&book).unwrap(),
            };
            doc.begin_save(intent, &revision, [PAGE].into(), cx)
        })
    });
    let (read, compared, _reader) = cx.update(|cx| {
        let readers = cx.global::<Session>().readers.clone();
        let reader = readers.inert_pdf(book.clone(), PAGE);
        let gates = (readers.push_open_gate(), readers.push_open_gate());
        let stored = crate::workspace::checkpoint::TabState {
            current_page: Some(7),
            ..Default::default()
        };
        let seed = Seed::of(crate::viewport::TabSeed {
            tab_id: Some("restored".into()),
            path: Some(book.clone()),
            from_disk: true,
            view: Some(crate::viewport::ViewState::from_checkpoint(&stored)),
            ..Default::default()
        });
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![seed], None, cx);
        (gates.0, gates.1, reader)
    });
    cx.run_until_parked();
    read.send(Ok(())).unwrap();
    cx.run_until_parked();
    let restored = cx.read(|cx| workspaces(cx).into_iter().find(|window| *window != handle));
    let tab = active(restored.unwrap(), cx);
    cx.read(|cx| {
        assert!(documents[0].read(cx).saving && !tab.read(cx).settled());
    });
    cancel_comparison(cx);
    compared.send(Ok(())).unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let tab = tab.read(cx);
        assert!(tab.shared().is_none(), "the cancelled file opened");
        assert!(tab.settled(), "nothing waits for the tab any more");
        let record = tab.checkpoint_tab("restored", "pane", cx);
        assert_eq!(record.source_ref.as_deref(), book.to_str());
        assert_eq!(record.current_page, Some(7), "the place in the file stays");
        assert_eq!(documents[0].read(cx).views(), 1);
    });
    let done = ticket.unwrap().unwrap().run();
    documents[0].update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_comparison_can_be_cancelled(cx: &mut TestAppContext) {
    let root = scratch("cancelled-comparison");
    let (handle, documents, gate, steps) = held_comparison(&root, cx);
    assert!(
        cancel(handle, cx).is_none(),
        "a quick comparison needs no notice"
    );
    cancel_comparison(cx);
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert!(cancel(handle, cx).is_none());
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

/// The copy of a protected file is ready, but the file is a newer one by now, which is open. The copy is a
/// document of its own: the open one has other content.
#[gpui::test]
fn a_finished_copy_never_joins_a_newer_version_of_its_file(cx: &mut TestAppContext) {
    drill::let_time_pass();
    let root = scratch("copy-of-the-version-before");
    let book = root.join("book.pdf");
    std::fs::write(&book, b"%PDF-1.4\n%before\n").unwrap();
    let copy_now = || {
        let mut edits = PilotEdit::new(book.clone(), None);
        let revision = crate::engine::file_revision(&book).unwrap();
        edits.import(vec![], &revision).unwrap();
        edits
    };
    let before = copy_now();
    std::fs::remove_file(&book).unwrap();
    let (_, documents) = window_with(&root, &["book.pdf"], cx);
    let same = copy_now();
    cx.update(|cx| {
        let joined = document::prepared(book.clone(), same, cx);
        assert!(joined == documents[0], "one version has one document");
        let own = document::prepared(book.clone(), before, cx);
        assert!(own != documents[0], "the copy went for another version");
    });
    cx.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
}

/// A share can stop answering when a protected file on it is looked up. The window goes on, and a tab used
/// otherwise meanwhile keeps what it has.
#[gpui::test]
fn looking_up_a_protected_file_holds_no_window(cx: &mut TestAppContext) {
    drill::let_time_pass();
    let root = scratch("protected-file-on-a-dead-share");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    for is_closed in [false, true] {
        handle
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(crate::shell::commands::NewTab), cx)
            })
            .unwrap();
        cx.run_until_parked();
        let asking = active(handle, cx);
        let gate = cx.read(|cx| cx.global::<Session>().readers.push_open_gate());
        handle
            .update(cx, |_, window, cx| {
                asking.update(cx, |viewer, cx| viewer.unlock(book.clone(), window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert!(asking.read(cx).owner().is_none(), "the window waited"));
        if is_closed {
            asking.update(cx, |viewer, cx| viewer.close_confirmed(cx));
        }
        gate.send(Ok(())).unwrap();
        cx.run_until_parked();
        let found = cx.read(|cx| asking.read(cx).owner().cloned());
        assert!(found.as_ref() == (!is_closed).then_some(&documents[0]));
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// The worker found the file protected and had it in hand. The tab is looked for by that, without asking the
/// disk again.
#[gpui::test]
fn a_refused_file_is_looked_for_as_the_worker_had_it(cx: &mut TestAppContext) {
    drill::let_time_pass();
    let root = scratch("refused-file");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    let grant = Grant::acquire(book.clone()).unwrap();
    show(handle, &documents[1], cx);
    std::fs::rename(&book, root.join("gone.pdf")).unwrap();
    cx.update(|cx| open_prepared_in(book.clone(), Some(grant), false, None, cx));
    cx.run_until_parked();
    assert!(front_document(handle, cx).1 == documents[0]);
    assert_eq!(tabs(handle, cx), 2);
    std::fs::remove_dir_all(root).unwrap();
}

/// A file is chosen while its Save runs, on a drive that proves nothing. It comes back to its tab once the
/// Save has ended, not as the version of before in a second one.
#[gpui::test]
fn a_file_chosen_during_its_save_comes_back_to_its_tab(cx: &mut TestAppContext) {
    let root = scratch("chosen-during-its-save");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    let [saved, other] = &documents[..] else {
        unreachable!()
    };
    // Saved before, so its next Save writes the same place without the engine.
    save_over(saved, &book, cx);
    show(handle, other, cx);
    cx.update(crate::application::present_for_test);
    let ticket = cx.update(|cx| {
        saved.update(cx, |doc, cx| {
            let revision = crate::engine::file_revision(&book).unwrap();
            let intent = document::FailedSave::SaveAs {
                path: book.clone(),
                fact: witness::choice(&book).unwrap(),
            };
            doc.begin_save(intent, &revision, [PAGE].into(), cx)
        })
    });
    let gate = cx.read(|cx| cx.global::<Session>().readers.push_open_gate());
    present_path(&book, None, cx);
    let done = ticket.unwrap().unwrap().run();
    gate.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(tabs(handle, cx), 2, "the version of before the Save opened");
    let _reader = cx.update(|cx| {
        saved.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
        (cx.global::<Session>().readers).inert_pdf(book.clone(), PAGE)
    });
    cx.executor().allow_parking();
    // The file is probed again on a thread of its own.
    for _ in 0..500 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if front_document(handle, cx).1 == *saved {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(front_document(handle, cx).1 == *saved);
    assert_eq!(tabs(handle, cx), 2);
    std::fs::remove_dir_all(root).unwrap();
}

/// A Save on a drive that no longer answers never ends. A file chosen meanwhile does not wait for ever: its
/// tab stays as it is, and nothing opens.
#[gpui::test]
fn a_file_chosen_during_an_endless_save_is_given_up(cx: &mut TestAppContext) {
    let root = scratch("chosen-during-an-endless-save");
    let book = root.join("book.pdf");
    let (handle, documents) = window_with(&root, &["book.pdf", "other.pdf"], cx);
    save_over(&documents[0], &book, cx);
    let ticket = cx.update(|cx| {
        documents[0].update(cx, |doc, cx| {
            let revision = crate::engine::file_revision(&book).unwrap();
            let intent = document::FailedSave::SaveAs {
                path: book.clone(),
                fact: witness::choice(&book).unwrap(),
            };
            doc.begin_save(intent, &revision, [PAGE].into(), cx)
        })
    });
    let done = ticket.unwrap().unwrap().run();
    present_path(&book, None, cx);
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(cancel(handle, cx).is_some(), "it waits for the Save");
    for _ in 0..110 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
    assert!(cancel(handle, cx).is_none(), "it still waits");
    cx.read(|cx| {
        let toasts = toasts_of(handle, cx).unwrap();
        let host = toasts.read(cx);
        let mut shown = host
            .ids()
            .into_iter()
            .filter_map(|id| host.item_for_test(&id));
        let failure = shown.find(|item| item.id.starts_with("open-failure-"));
        let failure = failure.expect("a message says why nothing opens");
        let reason = failure.description.as_deref().unwrap();
        assert!(reason.ends_with(": Document is busy"), "{reason}");
        assert_eq!(failure.actions.len(), 1, "Retry");
    });
    cx.read(|cx| assert!(documents[0].read(cx).saving));
    documents[0].update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
    cx.run_until_parked();
    assert_eq!(shown(handle, cx).len(), 2, "nothing opens later");
    std::fs::remove_dir_all(root).unwrap();
}

/// The document of every tab of the window.
fn shown(handle: WorkspaceHandle, cx: &mut TestAppContext) -> Vec<Entity<SharedDocument>> {
    cx.read(|cx| {
        (handle.read(cx).unwrap().agent_tabs().1.iter())
            .map(|tab| tab.3.read(cx).shared().unwrap().clone())
            .collect()
    })
}

/// A split of one file on a drive that proves nothing shares one document again after a restart.
#[gpui::test]
fn restored_tabs_of_one_file_share_its_document(cx: &mut TestAppContext) {
    let root = scratch("restored-split");
    let book = root.join("book.pdf");
    std::fs::write(&book, b"%PDF-1.4\n").unwrap();
    let _reader = cx.update(|cx| {
        let options = test_session(cx);
        let reader = (cx.global::<Session>().readers).inert_pdf(book.clone(), PAGE);
        assert!(!reader.grant().lasts(), "the drive proves nothing");
        let stored: crate::workspace::checkpoint::TabState = Default::default();
        let seeds = ["left", "right"].map(|id| {
            Seed::of(crate::viewport::TabSeed {
                tab_id: Some(id.into()),
                path: Some(book.clone()),
                from_disk: true,
                view: Some(crate::viewport::ViewState::from_checkpoint(&stored)),
                ..Default::default()
            })
        });
        window::open(options, seeds.into(), None, cx);
        reader
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let shown = shown(handle, cx);
    assert_eq!(shown.len(), 2);
    assert!(shown[0] == shown[1], "the split has two documents");
    std::fs::remove_dir_all(root).unwrap();
}

/// The same when one tab of the split slept.
#[gpui::test]
fn a_waking_tab_keeps_sharing_the_document_of_its_split(cx: &mut TestAppContext) {
    let root = scratch("waking-split");
    let (handle, documents) = window_with(&root, &["book.pdf"], cx);
    let left = active(handle, cx);
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx)
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(documents[0].read(cx).views(), 2));
    left.update(cx, |viewer, cx| {
        assert!(viewer.release_cold(cx));
        assert!(viewer.resume_if_cold(cx));
    });
    cx.run_until_parked();
    let shown = shown(handle, cx);
    assert_eq!(shown.len(), 2);
    assert!(shown[0] == shown[1], "the split has two documents");
    std::fs::remove_dir_all(root).unwrap();
}
