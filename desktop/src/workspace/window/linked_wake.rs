//! Restoring a source-only checkpoint must distinguish a linked view from another open of the file.
use super::*;
use crate::{history::pages::PageMap, layout::PageBox, pilot_edit::NoteDraft};
use gpui::TestAppContext;

const PAGE: PageBox = PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

fn restore(options: Options, stored: Stored, cx: &mut TestAppContext) -> WorkspaceHandle {
    cx.update(|cx| {
        let mut seeds = seeds(
            &stored,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Path::new(""),
            cx,
        );
        let links = RestoreLinks::new(std::slice::from_ref(&stored));
        links.prepare(&mut seeds);
        drop(open_restored(options, new_id("window"), stored, seeds, cx));
    });
    cx.run_until_parked();
    cx.read(|cx| session::workspaces(cx)[0])
}

#[derive(PartialEq)]
enum Case {
    Wake,
    Move,
    Restart,
    Close,
    CloseEdited,
    Independent,
    IndependentClean,
    Reverse,
}

fn check(case: Case, cx: &mut TestAppContext) {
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
        linked_to_tab_id: (id == "b"
            && !matches!(case, Case::Independent | Case::IndependentClean))
        .then(|| "a".into()),
        current_page: Some(if id == front { 1 } else { 3 }),
        zoom: Some(1.25),
        zoom_mode: Some("custom".into()),
        continuous_scroll: Some(false),
        ..Default::default()
    });
    let stored = Stored {
        directories: BTreeMap::new(),
        workspace: Workspace {
            native_placement: None,
            version: 1,
            captured_at: 0,
            active_pane_id: Some("pane".into()),
            active_tab_id: Some(front.into()),
            layout: None,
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
    let mut home = restore(options.clone(), stored, cx);
    if case == Case::Restart {
        let bytes = home
            .update(cx, |w, window, cx| {
                let bytes = w.capture(cx).encode();
                window.remove_window();
                bytes
            })
            .unwrap();
        cx.run_until_parked();
        home = restore(options, Stored::decode(&bytes).unwrap().unwrap(), cx);
    }
    cx.read(|cx| assert!(home.read(cx).unwrap().tabs[asleep].read(cx).is_cold()));
    if case == Case::IndependentClean {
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
                edits.import(vec![], "read").unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = "Keep this".into();
                edits.accept_sticky(note).unwrap();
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
            if case == Case::IndependentClean {
                return;
            }
            assert!(w.tabs[asleep].read(cx).is_cold());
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
        let linked = !matches!(
            case,
            Case::Independent | Case::IndependentClean | Case::Close
        );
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
fn independent_clean_opens_stay_separate_after_a_later_edit(cx: &mut TestAppContext) {
    check(Case::IndependentClean, cx);
}
