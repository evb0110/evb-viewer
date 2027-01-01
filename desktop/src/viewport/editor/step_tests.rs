//! Undo and Redo leave every view where its reader is.
use super::super::{
    Opened, Viewer, Zoom,
    tab::tests::{PAGE, editable_tab, linked},
};
use crate::{
    history::pages::PageMap,
    layout::{Scroll, ViewMode},
    pilot_edit::{NoteDrafts, PilotEdit},
    shell::{
        catalog::Command,
        commands::{Action, Origin},
    },
    store::Store,
    workspace::{navigation, session::Session},
};
use gpui::{Entity, TestAppContext, VisualTestContext};

fn highlight(viewer: &mut Viewer, page: u32, cx: &mut gpui::Context<Viewer>) {
    let (_, mut edits) = viewer.edit_snapshot().unwrap();
    edits
        .highlight(
            page,
            PAGE,
            &[[20., 180., 100., 180., 20., 166., 100., 166.]],
        )
        .unwrap();
    viewer.commit_edits(edits, cx);
}

fn step(view: &Entity<Viewer>, redo: bool, by: Origin, cx: &mut VisualTestContext) {
    let command = if redo { Command::Redo } else { Command::Undo };
    view.update_in(cx, |viewer, window, cx| {
        viewer.run_action(Action::Reader(command), by, window, cx)
    });
    cx.run_until_parked();
}

fn place(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> (usize, Scroll) {
    cx.refresh().unwrap();
    cx.run_until_parked();
    cx.read(|cx| (view.read(cx).page, view.read(cx).scroll))
}

/// Reads on `page`, a little below its top.
fn read(view: &Entity<Viewer>, page: usize, cx: &mut VisualTestContext) -> (usize, Scroll) {
    view.update(cx, |viewer, cx| {
        viewer.jump(page);
        cx.notify();
    });
    let top = place(view, cx).1.top;
    view.update(cx, |viewer, cx| {
        viewer.scroll_by(0., 37.);
        cx.notify();
    });
    let there = place(view, cx);
    assert!(there.1.top > top);
    there
}

#[gpui::test]
fn undo_and_redo_of_a_highlight_leave_the_page_where_it_is(cx: &mut TestAppContext) {
    let (dir, view, cx) = editable_tab("undo-stays", cx);
    for (mode, continuous, rotation) in [
        (ViewMode::Single, true, 0),
        (ViewMode::Single, true, 90),
        (ViewMode::Single, false, 0),
        (ViewMode::Facing, true, 0),
        (ViewMode::Facing, false, 0),
    ] {
        view.update(cx, |viewer, cx| {
            viewer.view_mode = mode;
            viewer.continuous = continuous;
            viewer.rotation = rotation;
            viewer.zoom = Zoom::Manual(3.0);
            highlight(viewer, 3, cx);
        });
        let start = read(&view, 1, cx);
        for (redo, by) in [(false, Origin::Keyboard), (true, Origin::Menu)] {
            let count = |cx: &gpui::App| view.read(cx).edit_snapshot().unwrap().1.live().count();
            let before = cx.read(count);
            step(&view, redo, by, cx);
            assert_ne!(cx.read(count), before);
            assert_eq!(place(&view, cx), start, "{mode:?} {continuous} {rotation}");
            cx.read(|cx| {
                assert!(!view.read(cx).can_navigate(navigation::Step::Back, cx));
            });
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn undo_in_one_half_of_a_split_moves_neither(cx: &mut TestAppContext) {
    let (panes, cx) = linked(cx, "undo-split");
    let (a, b, dir) = cx.read(|cx| {
        let panes = panes.read(cx);
        (panes.a.clone(), panes.b.clone(), panes.dir.clone())
    });
    a.update(cx, |viewer, cx| highlight(viewer, 3, cx));
    cx.run_until_parked();
    let fit = |view: &Entity<Viewer>, page: Option<usize>, cx: &mut VisualTestContext| {
        view.update(cx, |viewer, _| {
            viewer.fit((600., 400.), 1.);
            if let Some(page) = page {
                viewer.jump(page);
                viewer.scroll_by(0., 37.);
                viewer.fit((600., 400.), 1.);
            }
            (viewer.page, viewer.scroll)
        })
    };
    let start = [fit(&a, Some(1), cx), fit(&b, Some(2), cx)];
    step(&a, false, Origin::Keyboard, cx);
    assert_eq!([fit(&a, None, cx), fit(&b, None, cx)], start);
    cx.read(|cx| assert_eq!(b.read(cx).edit_snapshot().unwrap().1.live().count(), 0));
    let _ = std::fs::remove_dir_all(dir);
}

/// Runs `act`, which changes the bytes, and lets the view read them as `count` pages.
fn reread(
    view: &Entity<Viewer>,
    count: usize,
    cx: &mut VisualTestContext,
    act: impl FnOnce(&mut VisualTestContext),
) -> Opened {
    let readers = cx.update(|_, cx| cx.global::<Session>().readers.clone());
    let gate = readers.push_open_gate();
    act(cx);
    cx.run_until_parked();
    let path = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).view_path());
    let opened = readers.inert_pdf_pages(path, vec![PAGE; count]);
    drop(gate);
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!view.read(cx).reopening());
        assert_eq!(view.read(cx).pages().len(), count);
    });
    opened
}

#[gpui::test]
fn undo_of_a_page_change_keeps_the_sheet_at_its_height(cx: &mut TestAppContext) {
    for (name, map) in [
        ("delete", PageMap::delete(8, &[1]).unwrap()),
        ("move", PageMap::move_pages(8, &[1], 8).unwrap()),
        ("rotate", PageMap::touch(8, &[1]).unwrap()),
        ("insert", PageMap::insert(8, 1, 1).unwrap()),
    ] {
        let (dir, view, cx) = editable_tab(&format!("undo-page-{name}"), cx);
        let source = dir.join("sample.pdf");
        let revision = crate::engine::file_revision(&source).unwrap();
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(source, Some(store));
        edits.import(Vec::new(), &revision).unwrap();
        let basis = edits.ocr_basis().unwrap();
        let candidate = dir.join("changed.pdf");
        std::fs::write(&candidate, b"%PDF-1.4\n% changed\n").unwrap();
        let adopted = edits
            .adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false)
            .unwrap();
        edits.ocr_adopted(adopted);
        edits.page_map_for_test(map.clone());
        let _changed = reread(&view, map.next_count() as usize, cx, |cx| {
            view.update(cx, |viewer, cx| viewer.commit_edits(edits, cx));
        });
        read(&view, 5, cx);
        for (redo, map) in [(false, map.invert()), (true, map)] {
            let before = cx.read(|cx| view.read(cx).live_anchor());
            let _read = reread(&view, map.next_count() as usize, cx, |cx| {
                step(&view, redo, Origin::Keyboard, cx)
            });
            place(&view, cx);
            let after = cx.read(|cx| view.read(cx).live_anchor());
            let sheet = map.map(before.page as u32 - 1).unwrap() as usize + 1;
            assert_eq!(after.page, sheet, "{name}, redo {redo}");
            let moved = (after.page_y_fraction - before.page_y_fraction).abs();
            assert!(moved < 1e-6, "{name}, redo {redo}: {before:?} {after:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
