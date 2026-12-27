//! The way to what an Undo or Redo changed, for the reader who asked for it in this view.
use super::Viewer;
use crate::{
    layout::{Geometry, Rect},
    pilot_edit::Place,
};
use serde_json::json;

/// This much of a place, or of the view for one larger than it, counts as seen.
const SEEN: f64 = 1.0 / 3.0;

impl Viewer {
    /// The bytes that hold the change are the ones shown.
    pub(super) fn changed_places_ready(&self) -> bool {
        !self.reopening()
            && self
                .tab
                .changed_places
                .as_ref()
                .is_some_and(|(generation, _)| *generation <= self.shown_generation())
    }

    /// Goes to the first changed place once its pages are laid out, unless one of the places is in view.
    pub(super) fn show_changed_places(&mut self, cx: &gpui::App) {
        if self.geometry.is_none() || !self.changed_places_ready() {
            return;
        }
        let Some((generation, places)) = self.tab.changed_places.take() else {
            return;
        };
        let geometry = self.layout(self.viewport, self.scale_factor);
        // Later bytes may number the pages otherwise.
        if generation != self.shown_generation()
            || places.iter().any(|place| self.sees(&geometry, place))
        {
            return;
        }
        let Some(place) = places.first() else {
            return;
        };
        let page = place.page as usize + 1;
        self.reveal_place(place, cx);
        self.record(json!({"event": "change-shown", "page": page}));
    }

    pub(super) fn focus_place(&mut self, place: &Place, cx: &gpui::App) {
        if self
            .geometry
            .as_ref()
            .is_some_and(|geometry| self.sees(geometry, place))
        {
            self.page = place.page as usize + 1;
            self.finish_landing();
        } else {
            self.reveal_place(place, cx);
        }
    }

    fn reveal_place(&mut self, place: &Place, cx: &gpui::App) {
        let page = place.page as usize + 1;
        if let Some(part) = self.turned(place) {
            self.reveal_at(page, part.top, cx);
            let geometry = self.layout(self.viewport, self.scale_factor);
            if let Some(rect) = self.placed(&geometry, place) {
                self.scroll = geometry.reveal_across(
                    self.scroll,
                    self.geometry_page(page),
                    [rect.left, rect.left + rect.width],
                );
                self.finish_landing();
            }
        } else {
            self.explicit_jump(page, cx);
        }
    }

    /// The changed part of the page as the view shows it, turned with the view.
    fn turned(&self, place: &Place) -> Option<Rect> {
        let part = place.bounds?;
        let (right, bottom) = (1.0 - part.left - part.width, 1.0 - part.top - part.height);
        let (left, top) = match self.rotation {
            90 => (bottom, part.left),
            180 => (right, bottom),
            270 => (part.top, right),
            _ => (part.left, part.top),
        };
        let (mut width, mut height) = (part.width, part.height);
        if !self.rotation.is_multiple_of(180) {
            std::mem::swap(&mut width, &mut height);
        }
        Some(Rect {
            left,
            top,
            width,
            height,
        })
    }

    /// Where the place lies in the scrolled content, if its page is laid out.
    fn placed(&self, geometry: &Geometry, place: &Place) -> Option<Rect> {
        let page = place.page as usize + 1;
        let (first, last) = self.row();
        if !self.continuous && !(first..=last).contains(&page) {
            return None;
        }
        let sheet = *geometry.page_rects.get(self.geometry_page(page) - 1)?;
        let sheet = Rect {
            top: sheet.top - geometry.physical_scroll_origin,
            ..sheet
        };
        Some(self.turned(place).map_or(sheet, |part| Rect {
            left: sheet.left + part.left * sheet.width,
            top: sheet.top + part.top * sheet.height,
            width: part.width * sheet.width,
            height: part.height * sheet.height,
        }))
    }

    fn sees(&self, geometry: &Geometry, place: &Place) -> bool {
        // A flat line has no height, and still lies inside or outside.
        let seen = |start: f64, length: f64, from: f64, view: f64| {
            (start + length).min(from + view) - start.max(from) >= length.min(view) * SEEN
        };
        self.placed(geometry, place).is_some_and(|rect| {
            seen(rect.top, rect.height, self.scroll.top, self.viewport.1)
                && seen(rect.left, rect.width, self.scroll.left, self.viewport.0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Opened,
        tab::tests::{PAGE, editable_tab, linked},
    };
    use super::*;
    use crate::{
        history::pages::PageMap,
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

    fn place(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> (usize, f64) {
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.read(|cx| (view.read(cx).page, view.read(cx).scroll.top))
    }

    fn go(view: &Entity<Viewer>, page: usize, cx: &mut VisualTestContext) -> (usize, f64) {
        view.update(cx, |viewer, cx| {
            viewer.jump(page);
            cx.notify();
        });
        place(view, cx)
    }

    #[gpui::test]
    fn undo_reveals_a_hidden_change_and_redo_keeps_it_in_view(cx: &mut TestAppContext) {
        use crate::layout::ViewMode;
        for mode in [ViewMode::Single, ViewMode::Facing] {
            let (dir, view, cx) = editable_tab("undo-within-row", cx);
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages
                    .truncate(if mode == ViewMode::Single { 1 } else { 2 });
                doc.pages_generation += 1;
                viewer.view_mode = mode;
                viewer.zoom = super::super::Zoom::Manual(3.0);
                viewer.jump(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .highlight(0, PAGE, &[[270., 740., 340., 740., 270., 726., 340., 726.]])
                    .unwrap();
                viewer.commit_edits(edits, cx);
            });
            place(&view, cx);
            view.update(cx, |viewer, cx| {
                let before = viewer.scroll;
                if mode == ViewMode::Single {
                    viewer.scroll_by(0., 2000.);
                    assert!(viewer.scroll.top > before.top);
                } else {
                    viewer.scroll_by(2000., 0.);
                    assert!(viewer.scroll.left > before.left);
                }
                cx.notify();
            });
            place(&view, cx);
            let mut start = cx.read(|cx| view.read(cx).scroll);
            for redo in [false, true] {
                step(&view, redo, Origin::Keyboard, cx);
                place(&view, cx);
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    assert_eq!(
                        viewer.edit_snapshot().unwrap().1.live().count(),
                        usize::from(redo)
                    );
                    if redo {
                        assert_eq!(viewer.scroll, start, "{mode:?}");
                    } else {
                        assert_ne!(viewer.scroll, start, "{mode:?}");
                        let (_, edits) = viewer.edit_snapshot().unwrap();
                        let places = edits.next_places(crate::history::ledger::Direction::Redo);
                        assert!(viewer.sees(viewer.geometry.as_ref().unwrap(), &places[0]));
                        start = viewer.scroll;
                    }
                });
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn back_returns_from_the_next_row_immediately_and_after_settling(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("undo-back", cx);
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(3.0);
            highlight(viewer, 1, cx);
            viewer.jump(1);
            viewer.scroll_by(0., 360.);
            cx.notify();
        });
        let start = place(&view, cx);
        assert_eq!(start.0, 1);
        assert!(start.1 > 0.);
        for redo in [false, true] {
            step(&view, redo, Origin::Keyboard, cx);
            assert_eq!(place(&view, cx).0, 2);
            if redo {
                cx.executor().advance_clock(navigation::SETTLE);
                cx.run_until_parked();
            }
            view.update(cx, |viewer, cx| {
                assert!(viewer.can_navigate(navigation::Step::Back, cx));
                viewer.navigate(navigation::Step::Back, cx);
            });
            let back = place(&view, cx);
            assert_eq!(back.0, start.0);
            assert!((back.1 - start.1).abs() < 0.5, "{back:?} vs {start:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn undo_goes_to_a_change_out_of_view_and_stays_at_one_in_view(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("undo-shows-change", cx);
        for (continuous, rotation) in [(true, 0), (false, 0), (true, 90), (true, 180), (true, 270)]
        {
            view.update(cx, |viewer, cx| {
                viewer.continuous = continuous;
                viewer.rotation = rotation;
                viewer.zoom = super::super::Zoom::Manual(1.0);
                highlight(viewer, 3, cx);
            });
            let start = go(&view, 1, cx);
            step(&view, false, Origin::Keyboard, cx);
            assert_eq!(place(&view, cx).0, 4, "Undo: {continuous} {rotation}");
            view.update(cx, |viewer, cx| {
                let geometry = viewer.geometry.clone().unwrap();
                let (_, edits) = viewer.edit_snapshot().unwrap();
                let places = edits.next_places(crate::history::ledger::Direction::Redo);
                assert!(viewer.sees(&geometry, &places[0]));
                // Back returns to where the reader was.
                viewer.navigate(crate::workspace::navigation::Step::Back, cx);
            });
            assert_eq!(place(&view, cx).0, start.0);

            step(&view, true, Origin::Menu, cx);
            let there = place(&view, cx);
            assert_eq!(there.0, 4, "Redo: {continuous} {rotation}");
            // The change is in view now, also a little lower.
            view.update(cx, |viewer, cx| {
                viewer.scroll_by(0.0, 10.0);
                cx.notify();
            });
            let there = place(&view, cx);
            step(&view, false, Origin::Keyboard, cx);
            assert_eq!(place(&view, cx), there, "the page stands still");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_undo_by_the_assistant_or_in_another_pane_leaves_the_page(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("undo-by-assistant", cx);
        view.update(cx, |viewer, cx| highlight(viewer, 3, cx));
        let start = go(&view, 1, cx);
        step(&view, false, Origin::Agent, cx);
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 0);
        });
        assert_eq!(place(&view, cx), start);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_undo_in_one_pane_leaves_the_other_where_it_is(cx: &mut TestAppContext) {
        let (panes, cx) = linked(cx, "undo-other-pane");
        let (a, b, dir) = cx.read(|cx| {
            let panes = panes.read(cx);
            (panes.a.clone(), panes.b.clone(), panes.dir.clone())
        });
        a.update(cx, |viewer, cx| highlight(viewer, 3, cx));
        cx.run_until_parked();
        step(&a, false, Origin::Keyboard, cx);
        cx.read(|cx| {
            // Neither pane is laid out yet: only the one that asked has somewhere to go.
            assert!(a.read(cx).tab.changed_places.is_some());
            assert!(b.read(cx).tab.changed_places.is_none());
            assert_eq!(b.read(cx).edit_snapshot().unwrap().1.live().count(), 0);
        });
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
    fn undo_of_a_page_change_goes_to_the_pages_it_changed(cx: &mut TestAppContext) {
        let turned = PageMap::touch(8, &[5]).unwrap();
        for (name, map, undone, redone) in [
            ("delete", PageMap::delete(8, &[5]).unwrap(), 6, 6),
            ("move", PageMap::move_pages(8, &[2], 8).unwrap(), 3, 8),
            ("rotate", turned, 6, 6),
            ("insert", PageMap::insert(8, 6, 1).unwrap(), 7, 7),
        ] {
            let (dir, view, cx) = editable_tab(&format!("undo-page-{name}"), cx);
            let (before, after) = (map.previous_count() as usize, map.next_count() as usize);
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
            edits.page_map_for_test(map);
            let _changed = reread(&view, after, cx, |cx| {
                view.update(cx, |viewer, cx| viewer.commit_edits(edits, cx));
            });

            go(&view, 1, cx);
            let _undone = reread(&view, before, cx, |cx| {
                step(&view, false, Origin::Keyboard, cx)
            });
            assert_eq!(place(&view, cx).0, undone, "Undo of {name}");
            go(&view, 1, cx);
            let _redone = reread(&view, after, cx, |cx| {
                step(&view, true, Origin::Keyboard, cx)
            });
            assert_eq!(place(&view, cx).0, redone, "Redo of {name}");

            let start = go(&view, 1, cx);
            let _undone = reread(&view, before, cx, |cx| {
                step(&view, false, Origin::Agent, cx)
            });
            assert_eq!(place(&view, cx), start, "the Assistant's Undo of {name}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
