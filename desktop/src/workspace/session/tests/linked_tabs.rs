//! A restored tab that shares its document with another one joins it when it wakes, with the edits made
//! since. A tab that only names the same file keeps to itself.
use super::*;
use crate::{
    history::pages::PageMap,
    viewport::{Opened, Viewer},
};
use serde_json::Value;

const FIRST: &str = "tab-0b7c2d1e-1111-4222-8333-444455556661";
const SECOND: &str = "tab-0b7c2d1e-1111-4222-8333-444455556662";
const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

/// The record 0.1.637 writes of one PDF in two tabs, the second one hidden: its own capture and store
/// code made it, with only the path put in.
fn by_electron(path: &Path) -> Value {
    let pane = "pane-0b7c2d1e-1111-4222-8333-444455556663";
    json!({"version": 1, "tabs": {}, "layout": {"checkpoint": {
        "version": 1, "capturedAt": 1798215367032_i64, "activePaneId": pane, "activeTabId": FIRST,
        "layout": {"type": "leaf", "paneId": pane},
        "panes": [{"paneId": pane, "tabIds": [FIRST, SECOND], "activeTabId": FIRST}],
        "tabs": [
            {"tabId": FIRST, "paneId": pane, "sourceRef": path, "workingCopyRef": null,
                "requiresSaveAsOnFirstSave": false, "isDjvu": false, "currentPage": 1, "zoom": 1.25,
                "zoomMode": "custom", "continuousScroll": true, "viewMode": "single", "viewRotation": 0},
            {"tabId": SECOND, "paneId": pane, "sourceRef": path, "workingCopyRef": null,
                "linkedToTabId": FIRST,
                "requiresSaveAsOnFirstSave": false, "isDjvu": false, "currentPage": 3, "zoom": 1.25,
                "zoomMode": "custom", "continuousScroll": true, "viewMode": "single", "viewRotation": 0},
        ],
    }}})
}

fn decode(record: &Value) -> Stored {
    Stored::decode(&serde_json::to_vec(record).unwrap())
        .unwrap()
        .unwrap()
}

struct Restored {
    _dir: tempfile::TempDir,
    _reader: Opened,
}

/// Restores the windows `records` makes for one PDF of four pages, on a computer with little memory.
fn restore(records: impl FnOnce(&Path) -> Vec<Stored>, cx: &mut gpui::TestAppContext) -> Restored {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("Book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let reader = cx.update(|cx| {
        let mut options = test_session(cx);
        options.memory = Some(1 << 30);
        let readers = &cx.global::<Session>().readers;
        let reader = readers.inert_pdf_pages(path.clone(), vec![PAGE; 4]);
        for (index, stored) in records(&path).into_iter().enumerate() {
            let none = (BTreeMap::new(), BTreeMap::new());
            let seeds = window::seeds(&stored, &none.0, &none.1, Path::new(""), cx);
            let id = format!("window-{index}");
            drop(window::open_restored(
                options.clone(),
                id,
                stored,
                seeds,
                cx,
            ));
        }
        reader
    });
    cx.run_until_parked();
    Restored {
        _dir: dir,
        _reader: reader,
    }
}

fn tab(id: &str, cx: &mut gpui::TestAppContext) -> (WorkspaceHandle, Entity<Viewer>) {
    cx.read(|cx| {
        let mut found = workspaces(cx).into_iter().flat_map(|handle| {
            let tabs = handle.read(cx).unwrap().agent_tabs().1;
            let named = tabs.into_iter().filter(|(tab, ..)| *tab == id);
            named
                .map(|(.., viewer)| (handle, viewer.clone()))
                .collect::<Vec<_>>()
        });
        found.next().expect("the tab is in a window")
    })
}

fn document(id: &str, cx: &mut gpui::TestAppContext) -> Entity<SharedDocument> {
    let (_, viewer) = tab(id, cx);
    cx.read(|cx| viewer.read(cx).shared().expect("the tab is open").clone())
}

/// Leaves unsaved work in the document of `id`: a note, and its last page moved to the front.
fn edit(id: &str, cx: &mut gpui::TestAppContext) -> Entity<SharedDocument> {
    let shared = document(id, cx);
    cx.update(|cx| {
        shared.update(cx, |shared, cx| {
            shared.cancel_import(cx);
            let edits = shared.edits.as_mut().unwrap();
            edits.import(vec![], "read").unwrap();
            let mut draft =
                crate::pilot_edit::NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
            draft.text = "Unsaved edit".into();
            edits.accept_sticky(draft).unwrap();
            let map = PageMap::reorder(&[3, 0, 1, 2]).unwrap();
            shared.advance_generation(Some(&map));
            shared.moved(Some(map.into()), None);
            assert!(shared.dirty());
            cx.notify();
        });
    });
    cx.run_until_parked();
    shared
}

/// Goes to the hidden tab `id`, which must still be asleep.
fn wake(id: &str, cx: &mut gpui::TestAppContext) {
    let (window, viewer) = tab(id, cx);
    assert!(cx.read(|cx| viewer.read(cx).is_cold()));
    window
        .update(cx, |workspace, window, cx| {
            assert!(workspace.activate_tab(id, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn page(id: &str, cx: &mut gpui::TestAppContext) -> Option<u64> {
    let (_, viewer) = tab(id, cx);
    cx.read(|cx| viewer.read(cx).checkpoint_tab(id, "pane", cx).current_page)
}

#[gpui::test]
fn a_waking_tab_joins_the_edited_document_electron_linked_it_to(cx: &mut gpui::TestAppContext) {
    let _open = restore(|path| vec![decode(&by_electron(path))], cx);
    let edited = edit(FIRST, cx);
    wake(SECOND, cx);
    assert_eq!(document(SECOND, cx), edited);
    // Its page 3 is page 4 of the edited document.
    assert_eq!(page(SECOND, cx), Some(4));
    assert_eq!(cx.read(|cx| edited.read(cx).views()), 2);
}

#[gpui::test]
fn the_first_tab_joins_the_document_its_linked_tab_edited(cx: &mut gpui::TestAppContext) {
    let records = |path: &Path| {
        let mut record = by_electron(path);
        let checkpoint = &mut record["layout"]["checkpoint"];
        checkpoint["activeTabId"] = SECOND.into();
        checkpoint["panes"][0]["activeTabId"] = SECOND.into();
        vec![decode(&record)]
    };
    let _open = restore(records, cx);
    let edited = edit(SECOND, cx);
    wake(FIRST, cx);
    assert_eq!(document(FIRST, cx), edited);
    assert_eq!(page(FIRST, cx), Some(2));
}

/// The link is gone, names a tab that is gone, or names a tab with another file: the file opens as it
/// was saved, though a tab with the same path has edits.
#[gpui::test]
fn a_waking_tab_without_a_true_link_opens_the_saved_file(cx: &mut gpui::TestAppContext) {
    for link in [Value::Null, "tab-gone".into(), "tab-other".into()] {
        let records = |path: &Path| {
            let mut record = by_electron(path);
            let checkpoint = &mut record["layout"]["checkpoint"];
            checkpoint["tabs"][1]["linkedToTabId"] = link.clone();
            let mut other = checkpoint["tabs"][0].clone();
            other["tabId"] = "tab-other".into();
            other["sourceRef"] = path.with_file_name("Other.pdf").to_string_lossy().into();
            let tabs = checkpoint["tabs"].as_array_mut().unwrap();
            tabs.insert(0, other);
            checkpoint["panes"][0]["tabIds"] = json!(["tab-other", FIRST, SECOND]);
            vec![decode(&record)]
        };
        let _open = restore(records, cx);
        let edited = edit(FIRST, cx);
        wake(SECOND, cx);
        let own = document(SECOND, cx);
        assert_ne!(own, edited, "{link}");
        assert!(!cx.read(|cx| own.read(cx).dirty()), "{link}");
        assert_eq!(page(SECOND, cx), Some(3), "{link}");
        cx.update(|cx| {
            for window in cx.windows() {
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
            }
        });
        cx.run_until_parked();
    }
}

/// The linked tab is asleep in another window: it was there at the last quit, or it goes there now.
#[gpui::test]
fn a_linked_tab_joins_from_another_window(cx: &mut gpui::TestAppContext) {
    let records = |path: &Path| {
        let mut first = by_electron(path);
        let checkpoint = &mut first["layout"]["checkpoint"];
        checkpoint["tabs"].as_array_mut().unwrap().pop();
        checkpoint["panes"][0]["tabIds"] = json!([FIRST]);
        let mut second = by_electron(path);
        let checkpoint = &mut second["layout"]["checkpoint"];
        let pane = checkpoint["activePaneId"].clone();
        checkpoint["tabs"][0] =
            serde_json::to_value(checkpoint::TabState::blank("tab-start".into(), None)).unwrap();
        checkpoint["tabs"][0]["paneId"] = pane;
        checkpoint["activeTabId"] = "tab-start".into();
        checkpoint["panes"][0]["tabIds"] = json!(["tab-start", SECOND]);
        checkpoint["panes"][0]["activeTabId"] = "tab-start".into();
        vec![decode(&first), decode(&second)]
    };
    let _open = restore(records, cx);
    assert_ne!(tab(FIRST, cx).0, tab(SECOND, cx).0);
    let edited = edit(FIRST, cx);
    wake(SECOND, cx);
    assert_eq!(document(SECOND, cx), edited);
    assert_eq!(page(SECOND, cx), Some(4));
}

#[gpui::test]
fn a_sleeping_linked_tab_joins_when_it_moves_to_a_new_window(cx: &mut gpui::TestAppContext) {
    let _open = restore(|path| vec![decode(&by_electron(path))], cx);
    let edited = edit(FIRST, cx);
    let (from, _) = tab(SECOND, cx);
    from.update(cx, |workspace, window, cx| {
        workspace.transfer(SECOND, window::Target::NewWindow, window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_ne!(tab(SECOND, cx).0, from);
    assert_eq!(document(SECOND, cx), edited);
    assert_eq!(page(SECOND, cx), Some(4));
}

/// A tab that never woke keeps its link in the record this app writes.
#[gpui::test]
fn the_record_of_a_sleeping_tab_keeps_its_link(cx: &mut gpui::TestAppContext) {
    let _open = restore(|path| vec![decode(&by_electron(path))], cx);
    let links = |cx: &mut gpui::TestAppContext| {
        let (window, _) = tab(FIRST, cx);
        let stored = window
            .update(cx, |workspace, _, cx| workspace.capture(cx))
            .unwrap();
        let tabs = stored.workspace.tabs.into_iter();
        tabs.map(|tab| tab.linked_to_tab_id).collect::<Vec<_>>()
    };
    assert!(cx.read(|cx| cx.windows().len()) == 1);
    assert_eq!(links(cx), [None, Some(FIRST.to_owned())]);
    wake(SECOND, cx);
    assert_eq!(links(cx), [None, Some(FIRST.to_owned())]);
}
