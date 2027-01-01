//! Restoring a source-only checkpoint must distinguish a linked view from another open of the file.
use super::*;
use crate::{history::pages::PageMap, layout::PageBox, pilot_edit::NoteDraft};
use gpui::TestAppContext;

const PAGE: PageBox = PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

fn restore(
    options: &Options,
    windows: Vec<Stored>,
    silent: bool,
    cx: &mut TestAppContext,
) -> WorkspaceHandle {
    cx.update(|cx| {
        let links = RestoreLinks::new(&windows);
        for stored in windows {
            let mut seeds = seeds(
                &stored,
                &BTreeMap::new(),
                &BTreeMap::new(),
                Path::new(""),
                cx,
            );
            links.prepare(&mut seeds);
            if silent {
                seeds[1].tab.silent = Some(Silent::default());
            }
            drop(open_restored(
                options.clone(),
                new_id("window"),
                stored,
                seeds,
                cx,
            ));
        }
    });
    cx.run_until_parked();
    cx.read(|cx| session::workspaces(cx)[0])
}

fn capture_all(cx: &mut TestAppContext) -> Vec<Stored> {
    cx.read(session::workspaces)
        .into_iter()
        .map(|window| {
            let bytes = window
                .update(cx, |w, _, cx| w.capture(cx).encode())
                .unwrap();
            Stored::decode(&bytes).unwrap().unwrap()
        })
        .collect()
}

fn check_windows(options: &Options, stored: Stored, cx: &mut TestAppContext) {
    let mut other = stored.clone();
    for (tab, id) in other.workspace.tabs.iter_mut().zip(["c", "d"]) {
        tab.tab_id = id.into();
        tab.linked_to_tab_id = Some("a".into());
    }
    other.workspace.active_tab_id = Some("c".into());
    other.workspace.panes[0].active_tab_id = Some("c".into());
    other.workspace.panes[0].tab_ids = vec!["c".into(), "d".into()];
    restore(options, vec![stored, other], false, cx);
    for round in 0..=2 {
        let windows = capture_all(cx);
        assert_eq!(windows.len(), 2);
        let tabs: Vec<_> = windows.iter().flat_map(|w| &w.workspace.tabs).collect();
        let roots: Vec<_> = tabs
            .iter()
            .filter(|t| t.linked_to_tab_id.is_none())
            .collect();
        assert_eq!(roots.len(), 1);
        let root = &roots[0].tab_id;
        assert!(
            tabs.iter()
                .all(|t| &t.tab_id == root || t.linked_to_tab_id.as_ref() == Some(root))
        );
        assert_eq!(tabs.len(), if round == 0 { 4 } else { 3 });
        if round == 2 {
            break;
        }
        let handles = cx.read(session::workspaces);
        if round == 0 {
            let home = cx.read(|cx| {
                *handles
                    .iter()
                    .find(|h| h.read(cx).unwrap().tabs.contains_key(root))
                    .unwrap()
            });
            home.update(cx, |w, window, cx| w.close_tab(root, window, cx))
                .unwrap();
            cx.run_until_parked();
        }
        let next = capture_all(cx);
        assert!(next.iter().all(|w| w.directories.is_empty()));
        if round == 0 {
            assert!(
                next.iter()
                    .flat_map(|w| &w.workspace.tabs)
                    .all(|t| &t.tab_id != root && t.linked_to_tab_id.as_ref() != Some(root))
            );
        }
        for handle in handles {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        cx.run_until_parked();
        restore(options, next, false, cx);
    }
}

#[derive(PartialEq)]
enum Case {
    Wake,
    Saved,
    Move,
    Restart,
    Close,
    CloseEdited,
    Independent,
    Clean,
    SecondOpen,
    SilentDrive,
    SilentReplaced,
    MissingRoot,
    Weak,
    Windows,
    Reverse,
}

fn check(case: Case, cx: &mut TestAppContext) {
    // A just-created file has a weak change time. These opens use a stable local file
    // so the revision check permits sharing and the dirty-owner rule is exercised.
    if case == Case::Weak {
        crate::store::drill::testing::no_file_ids();
    } else {
        crate::store::drill::testing::let_time_pass();
    }
    check_file(case, cx);
    crate::store::drill::testing::clear();
}

fn check_file(case: Case, cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let (options, _reader) = cx.update(|cx| {
        let mut options = session::tests::test_session(cx);
        options.memory = Some(1 << 30);
        let reader = cx
            .global::<session::Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![PAGE; 4]);
        (options, reader)
    });
    let (front, asleep) = if case == Case::Reverse {
        ("b", "a")
    } else {
        ("a", "b")
    };
    let tabs = ["a", "b"].map(|id| TabState {
        tab_id: id.into(),
        pane_id: Some("pane".into()),
        source_ref: Some(path.to_string_lossy().into_owned()),
        linked_to_tab_id: if case == Case::MissingRoot {
            Some("outside".into())
        } else {
            (id == "b" && !matches!(case, Case::Independent | Case::Clean)).then(|| "a".into())
        },
        current_page: Some(if id == front { 1 } else { 3 }),
        zoom: Some(1.25),
        zoom_mode: Some("custom".into()),
        continuous_scroll: Some(false),
        ..Default::default()
    });
    let mut stored = Stored {
        partial: false,
        directories: BTreeMap::new(),
        workspace: Workspace {
            native_placement: None,
            version: 1,
            captured_at: 0,
            active_pane_id: Some("pane".into()),
            active_tab_id: Some(front.into()),
            layout: None,
            sidebar_open: None,
            assistant_open: None,
            panes: vec![PaneState {
                pane_id: "pane".into(),
                tab_ids: vec!["a".into(), "b".into()],
                active_tab_id: Some(front.into()),
            }],
            tabs: tabs.into(),
            not_reopened: None,
            restoring: false,
        },
    };
    if case == Case::Saved {
        use crate::store::{
            Store,
            directory::{DocumentDirectory, Init, Name},
        };
        use crate::workspace::checkpoint::Checkpoints;
        let store = Store::open(&dir.path().join("store")).unwrap();
        let clean = DocumentDirectory::create(
            &store,
            Name::File("book.pdf"),
            None,
            Init::Destination(&path),
        )
        .unwrap();
        for tab in [front, asleep] {
            stored.directories.insert(tab.into(), clean.id().to_owned());
        }
        drop(clean);
        let checkpoints = Checkpoints::new(store);
        checkpoints.write("w-split", &stored).unwrap();
        let mut claim = checkpoints.plan_claim().unwrap();
        checkpoints.remove_leftovers_but(&Default::default(), &mut claim.windows);
        stored = claim.windows.remove(0);
    }
    if case == Case::Windows {
        return check_windows(&options, stored, cx);
    }
    let silent = matches!(case, Case::SilentDrive | Case::SilentReplaced);
    let mut home = restore(&options, vec![stored], silent, cx);
    if case == Case::Restart {
        let mut view = gpui::VisualTestContext::from_window(home.window(), cx);
        // Follow links in both tabs, leaving the second tab in the background at restart.
        for (id, from, to) in [(asleep, 1, 3), (front, 4, 1)] {
            home.update(cx, |w, window, cx| assert!(w.activate_tab(id, window, cx)))
                .unwrap();
            cx.run_until_parked();
            for page in [from, to] {
                let tab = cx.read(|cx| home.read(cx).unwrap().tabs[id].clone());
                tab.update(cx, |v, cx| {
                    let key = v.shared().unwrap().read(cx).key;
                    assert!(v.follow_page_reference(key, page, cx));
                });
                view.update(|window, cx| window.draw(cx).clear(cx));
                cx.executor()
                    .advance_clock(crate::workspace::navigation::SETTLE);
                cx.run_until_parked();
            }
        }
        let bytes = home
            .update(cx, |w, window, cx| {
                let checkpoint = w.capture(cx);
                assert!(
                    checkpoint
                        .workspace
                        .tabs
                        .iter()
                        .all(|t| t.navigation.is_some())
                );
                let bytes = checkpoint.encode();
                window.remove_window();
                bytes
            })
            .unwrap();
        cx.run_until_parked();
        home = restore(
            &options,
            vec![Stored::decode(&bytes).unwrap().unwrap()],
            false,
            cx,
        );
    }
    let renamed = path.with_file_name("renamed.pdf");
    let _renamed_reader = (case == Case::SilentDrive).then(|| {
        std::fs::write(&renamed, b"%PDF-1.4\n").unwrap();
        cx.update(|cx| {
            let w = home.read(cx).unwrap();
            let peer = w.tabs[asleep].read(cx);
            assert!(peer.silent().is_some());
            let owner = w.tabs[front].read(cx).shared().unwrap().clone();
            assert_eq!(peer.shared(), Some(&owner));
            let reader = cx
                .global::<session::Session>()
                .readers
                .inert_pdf_pages(renamed.clone(), vec![PAGE; 4]);
            owner.update(cx, |doc, _| {
                doc.set_test_destination(renamed.clone());
                doc.saved_for_test();
                doc.adopt_grant(reader.grant());
            });
            reader
        })
    });
    if !silent {
        cx.read(|cx| assert!(home.read(cx).unwrap().tabs[asleep].read(cx).is_cold()));
    }
    if case == Case::SecondOpen {
        let third = home
            .update(cx, |w, window, cx| {
                w.add(
                    Seed::of(TabSeed {
                        path: Some(path.clone()),
                        ..Default::default()
                    }),
                    false,
                    window,
                    cx,
                )
            })
            .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let w = home.read(cx).unwrap();
            assert!(w.tabs[asleep].read(cx).is_cold());
            assert_eq!(
                w.tabs[&third].read(cx).shared(),
                w.tabs[front].read(cx).shared()
            );
        });
    }
    if case == Case::Clean {
        home.update(cx, |w, window, cx| {
            assert!(w.activate_tab(asleep, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    }
    if case == Case::Close {
        home.update(cx, |w, window, cx| w.close_tab(front, window, cx))
            .unwrap();
    } else {
        cx.update(|cx| {
            let owner = home.read(cx).unwrap().tabs[front]
                .read(cx)
                .shared()
                .unwrap()
                .clone();
            owner.update(cx, |doc, cx| {
                doc.cancel_import(cx);
                let edits = doc.edits.as_mut().unwrap();
                if case == Case::Weak {
                    edits.remember_content(1024);
                }
                edits.import(vec![], "read").unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "Keep this".into();
                edits.accept_sticky(note).unwrap();
                if matches!(case, Case::SilentReplaced | Case::Weak | Case::Saved) {
                    assert!(doc.dirty());
                    cx.notify();
                    return;
                }
                // The page operation supplies the complete inventory parsed from the
                // reordered bytes. An empty inventory would erase the note before wake.
                let map = PageMap::reorder(&[3, 0, 1, 2]).unwrap();
                let mut moved = edits
                    .live()
                    .next()
                    .expect("sibling accepted the note")
                    .clone();
                assert_eq!(moved.fields["contents"], "Keep this");
                moved.page_index = map.map(moved.page_index).unwrap();
                doc.commit_pages_for_test(map, vec![moved], cx);
                assert!(doc.dirty());
            });
        });
        cx.run_until_parked();
        if matches!(case, Case::SilentReplaced | Case::Weak | Case::Saved) {
            let replacement = (case == Case::SilentReplaced).then(|| {
                std::fs::write(&path, b"%PDF-1.4\nreplacement bytes\n").unwrap();
                cx.update(|cx| {
                    cx.global::<session::Session>()
                        .readers
                        .inert_pdf_pages(path.clone(), vec![PAGE; 2])
                })
            });
            home.update(cx, |w, window, cx| {
                if replacement.is_some() {
                    w.tabs[asleep].update(cx, |v, cx| v.drive_answered(None, cx));
                }
                assert!(w.activate_tab(asleep, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                let w = home.read(cx).unwrap();
                let peer = w.tabs[asleep].read(cx);
                let sibling = w.tabs[front].read(cx);
                assert_eq!(peer.shared(), sibling.shared());
                let owner = sibling.shared().unwrap().read(cx);
                assert!(owner.dirty());
                assert!(
                    owner
                        .edits
                        .as_ref()
                        .unwrap()
                        .live()
                        .any(|item| item.fields["contents"] == "Keep this")
                );
                assert_eq!(sibling.page_count(), 4);
                assert_eq!(owner.page_count_for_test(), 4);
                if replacement.is_some() {
                    assert!(!peer.has_document_or_cold());
                    assert!(peer.has_editor_feedback_for_test());
                    assert!(peer.silent().is_some());
                } else {
                    assert_eq!(peer.page_count(), 4);
                    assert!(peer.opened_ok());
                }
            });
            if case == Case::Saved {
                home.update(cx, |w, window, cx| {
                    w.tabs[asleep].update(cx, |v, cx| v.handle_undo_redo(false, window, cx));
                })
                .unwrap();
                cx.run_until_parked();
                cx.read(|cx| {
                    let owner = home.read(cx).unwrap().tabs[front]
                        .read(cx)
                        .shared()
                        .unwrap()
                        .read(cx);
                    let edits = owner.edits.as_ref().unwrap();
                    assert!(edits.live().next().is_none() && edits.can_redo());
                });
            }
            return;
        }
        home.update(cx, |w, window, cx| {
            let sibling = w.tabs[front].read(cx).shared().unwrap().read(cx);
            assert!(
                sibling
                    .edits
                    .as_ref()
                    .unwrap()
                    .live()
                    .any(|item| { item.page_index == 1 && item.fields["contents"] == "Keep this" }),
                "sibling must still show the note after the reorder settles"
            );
            if case == Case::Clean {
                return;
            }
            if case == Case::SilentDrive {
                assert_eq!(
                    w.tabs[asleep].read(cx).silent_file(),
                    Some(renamed.as_path())
                );
                w.tabs[asleep].update(cx, |v, cx| v.drive_answered(None, cx));
            } else {
                assert!(w.tabs[asleep].read(cx).is_cold());
            }
            if case == Case::CloseEdited {
                w.close_tab(front, window, cx);
            } else if case == Case::Move {
                w.transfer(asleep, Target::NewWindow, window, cx);
            } else {
                assert!(w.activate_tab(asleep, window, cx));
            }
        })
        .unwrap();
    }
    cx.run_until_parked();
    cx.read(|cx| {
        let destination = session::workspaces(cx)
            .into_iter()
            .find(|h| h.read(cx).unwrap().tabs.contains_key(asleep))
            .unwrap();
        assert_eq!(destination != home, case == Case::Move);
        let view = destination.read(cx).unwrap().tabs[asleep].read(cx);
        let owner = view.shared().unwrap().read(cx);
        let linked = !matches!(case, Case::Independent | Case::Close);
        let page = view.checkpoint_tab(asleep, "pane", cx).current_page;
        let has_note =
            owner.edits.as_ref().unwrap().live().any(|item| {
                item.fields.get("contents").and_then(|s| s.as_str()) == Some("Keep this")
            });
        assert_eq!((page, has_note), (Some(if linked { 4 } else { 3 }), linked));
        if matches!(case, Case::Close | Case::CloseEdited) {
            assert!(!home.read(cx).unwrap().tabs.contains_key(front));
        } else {
            let sibling = home.read(cx).unwrap().tabs[front]
                .read(cx)
                .shared()
                .unwrap();
            assert!(sibling.read(cx).dirty());
            assert_eq!(view.shared() == Some(sibling), linked);
        }
    });
    if case == Case::Restart {
        // [4, 1, 2, 3] puts the old pages 1 and 4 at 2 and 1 respectively.
        for (id, expected) in [(asleep, 2), (front, 1)] {
            home.update(cx, |w, window, cx| assert!(w.activate_tab(id, window, cx)))
                .unwrap();
            cx.run_until_parked();
            let mut view = gpui::VisualTestContext::from_window(home.window(), cx);
            view.update(|window, cx| window.draw(cx).clear(cx));
            view.dispatch_action(crate::shell::commands::NavigateBack);
            cx.run_until_parked();
            let page = cx.read(|cx| home.read(cx).unwrap().tabs[id].read(cx).page_for_test());
            assert_eq!(page, expected, "Back in tab {id}");
        }
    }
}

#[gpui::test]
fn waking_a_saved_split_view_can_undo_its_siblings_edit(cx: &mut TestAppContext) {
    check(Case::Saved, cx);
}

#[gpui::test]
fn wake_after_sibling_edit(cx: &mut TestAppContext) {
    check(Case::Wake, cx);
}

#[gpui::test]
fn wake_when_the_link_points_to_the_sleeping_tab(cx: &mut TestAppContext) {
    check(Case::Reverse, cx);
}

#[gpui::test]
fn wake_in_a_new_window(cx: &mut TestAppContext) {
    check(Case::Move, cx);
}

#[gpui::test]
fn wake_after_checkpoint_restart(cx: &mut TestAppContext) {
    check(Case::Restart, cx);
}

#[gpui::test]
fn wake_after_closing_the_clean_sibling(cx: &mut TestAppContext) {
    check(Case::Close, cx);
}

#[gpui::test]
fn independent_opens_do_not_inherit_unsaved_work(cx: &mut TestAppContext) {
    check(Case::Independent, cx);
}

#[gpui::test]
fn wake_after_closing_the_edited_sibling(cx: &mut TestAppContext) {
    check(Case::CloseEdited, cx);
}

#[gpui::test]
fn clean_restored_opens_share_subsequent_edits(cx: &mut TestAppContext) {
    check(Case::Clean, cx);
}

#[gpui::test]
fn second_open_before_wake_joins_the_clean_reader(cx: &mut TestAppContext) {
    check(Case::SecondOpen, cx);
}

#[gpui::test]
fn silent_peer_follows_the_new_destination_and_page_order(cx: &mut TestAppContext) {
    check(Case::SilentDrive, cx);
}

#[gpui::test]
fn surviving_tabs_share_one_root_across_windows_and_two_restarts(cx: &mut TestAppContext) {
    check(Case::Windows, cx);
}

#[gpui::test]
fn retry_never_projects_notes_onto_replaced_bytes(cx: &mut TestAppContext) {
    check(Case::SilentReplaced, cx);
}

#[gpui::test]
fn siblings_restore_together_without_the_root_window(cx: &mut TestAppContext) {
    check(Case::MissingRoot, cx);
}

#[gpui::test]
fn unchanged_weak_file_keeps_the_linked_edit_on_wake(cx: &mut TestAppContext) {
    check(Case::Weak, cx);
}
