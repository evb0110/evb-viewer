//! What a view painted over the bytes before a Save, until its pages show the saved bytes.

use super::*;
use crate::pilot_edit::PilotEdit;

#[derive(Default)]
pub(in crate::viewport) struct Settling {
    /// The document's bytes are from before the last Save: its pictures and slices stay as they are
    /// until the view has read the saved bytes.
    stale: bool,
    /// Each saved annotation with the generation whose bytes hold it.
    kept: Vec<(Entity, u64)>,
    version: u64,
}

impl Settling {
    pub(super) fn version(&self) -> u64 {
        self.version
    }
}

impl Document {
    /// A Save made `generation` with `edits`, and this view still shows the bytes before it.
    pub(in crate::viewport) fn settle(&mut self, edits: &PilotEdit, generation: u64) {
        self.settling.stale = true;
        let painted = self.edits.iter().flat_map(PilotEdit::overlays);
        self.settling.kept.extend(
            painted
                .filter(|entity| entity.kind != Kind::Note && unchanged(edits, entity))
                .map(|entity| (entity.clone(), generation)),
        );
        self.settling.version += 1;
    }

    pub(in crate::viewport) fn stale(&self) -> bool {
        self.settling.stale
    }

    /// Carries the kept annotations from `previous`, the same pages before the Save, to the saved bytes.
    pub(in crate::viewport) fn keep_settling(&mut self, previous: Settling) {
        self.settling.kept = previous.kept;
        self.settling.version = previous.version.wrapping_add(1);
    }

    /// One-based `page` shows the bytes of `generation`: its picture holds what they hold.
    pub(in crate::viewport) fn page_settled(&mut self, page: u32, generation: u64) {
        let before = self.settling.kept.len();
        self.settling
            .kept
            .retain(|(entity, saved)| entity.page_index + 1 != page || *saved > generation);
        if self.settling.kept.len() != before {
            self.settling.version += 1;
        }
    }

    /// The annotations of zero-based `page_index` the view draws itself, each once: the live history's,
    /// and those of a Save the picture does not show yet.
    pub(in crate::viewport) fn painted_on(&self, page_index: u32) -> impl Iterator<Item = &Entity> {
        self.edits.iter().flat_map(move |edits| {
            edits
                .note_icons_on(page_index)
                .chain(
                    self.kept(edits)
                        .filter(move |entity| entity.page_index == page_index),
                )
                .chain(edits.overlays_on(page_index))
        })
    }

    /// The pictures the view draws itself, on every page: their pixels stay while the reader is elsewhere.
    pub(in crate::viewport) fn painted_pictures(&self) -> impl Iterator<Item = &Entity> {
        self.edits.iter().flat_map(|edits| {
            self.kept(edits)
                .filter(|entity| entity.kind == Kind::PlacedImage)
                .chain(edits.changed_pictures())
        })
    }

    /// The annotations of a Save the pages do not show yet, as far as nothing changed them since.
    fn kept<'a>(&'a self, edits: &'a PilotEdit) -> impl Iterator<Item = &'a Entity> {
        let kept = self.settling.kept.iter().map(|(entity, _)| entity);
        kept.filter(|entity| unchanged(edits, entity))
    }

    #[cfg(test)]
    pub(in crate::viewport) fn painted_annotations(&self) -> impl Iterator<Item = &Entity> {
        (0..self.pages.len() as u32).flat_map(|page| self.painted_on(page))
    }
}

/// Whether the history holds `entity` as it was painted, and saved.
fn unchanged(edits: &PilotEdit, entity: &Entity) -> bool {
    edits
        .get(&entity.identity.id)
        .is_some_and(|live| live.revision == entity.revision && !live.is_dirty())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        tiles::Delivery,
        viewport::tab::tests::{PAGE, editable_tab},
        workspace::session::Session,
    };
    use gpui::{VisualTestContext, size};

    /// The reader the reopen joins, and what lets it start.
    type Gated = (
        crate::viewport::Opened,
        futures::channel::oneshot::Sender<Result<(), crate::engine::Error>>,
    );

    /// Delivers every visible tile the view asked for.
    fn deliver(viewer: &mut Viewer) {
        deliver_drawn(viewer, |_, key| {
            image::RgbaImage::new(key.rect[2], key.rect[3])
        });
    }

    /// As `deliver`, with the BGRA pixels `draw` makes.
    pub(in crate::viewport::annotations) fn deliver_drawn(
        viewer: &mut Viewer,
        mut draw: impl FnMut(&Document, &crate::tiles::TileKey) -> image::RgbaImage,
    ) {
        let doc = viewer.document.as_mut().unwrap();
        let mut generation = 1u64 << 63;
        loop {
            generation += 1;
            if generation > viewer.tile_request_id {
                if doc
                    .tiles
                    .next_visible_request(generation, &viewer.ledger)
                    .is_none()
                {
                    break;
                }
                viewer.tile_request_id = generation;
            }
            if let Delivery::Ready(key) = doc.tiles.delivered(generation, true, &mut viewer.ledger)
            {
                let pixels = draw(doc, &key);
                let image = crate::viewport::page_picture(pixels).unwrap();
                doc.tiles.uploaded(&key, image, &mut viewer.ledger);
            }
        }
    }

    fn draw(view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext) {
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// One frame of page 1: the revision its picture shows, and the kinds the view draws over it.
    fn frame(view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext) -> (String, Vec<Kind>) {
        view.update(cx, |viewer, _| {
            let geometry = viewer.geometry.clone().unwrap();
            let placed = viewer.place(&geometry, viewer.scale_factor);
            let bounds = gpui::Bounds::new(point(px(0.), px(0.)), size(px(900.), px(700.)));
            let frame = viewer.frame(&placed, bounds, viewer.scale_factor);
            let picture = frame
                .images
                .iter()
                .filter_map(|(_, _, key)| key.as_ref())
                .find(|key| key.page == 1)
                .expect("page 1 has a picture");
            let doc = viewer.document.as_ref().unwrap();
            let kinds = doc.painted_annotations().map(|entity| entity.kind);
            (picture.revision.to_string(), kinds.collect())
        })
    }

    fn edit(
        view: &gpui::Entity<Viewer>,
        cx: &mut VisualTestContext,
        change: impl FnOnce(&mut PilotEdit),
    ) {
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            change(&mut edits);
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
    }

    /// Draws an ink line and a translucent highlight, saves, and stops before the saved bytes open.
    fn save_two(view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext) -> Gated {
        edit(view, cx, |edits| {
            edits.set_fake_publish_for_test();
            edits
                .ink(0, &[vec![[0.1, 0.1], [0.4, 0.2]]], "#ff0000", 3., 1.)
                .unwrap();
            edits
                .highlight(0, PAGE, &[[72., 700., 200., 700., 72., 680., 200., 680.]])
                .unwrap();
        });
        draw(view, cx);
        view.update(cx, |viewer, _| deliver(viewer));
        draw(view, cx);
        assert_eq!(
            frame(view, cx),
            ("rev-1".into(), vec![Kind::Shape, Kind::TextMarkup])
        );
        save(view, cx)
    }

    /// Saves, and stops before the saved bytes open.
    fn save(view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext) -> Gated {
        cx.update(|_, cx| {
            let readers = cx.global::<Session>().readers.clone();
            let shared = view.read(cx).shared().cloned().unwrap();
            let opened = readers.inert_pdf_pages(shared.read(cx).view_path(), vec![PAGE; 4]);
            let gate = readers.push_open_gate();
            shared.update(cx, |shared, cx| {
                let ticket = shared
                    .begin_save(
                        crate::workspace::document::FailedSave::Save,
                        "rev-1",
                        vec![PAGE; 4].into(),
                        cx,
                    )
                    .unwrap()
                    .unwrap();
                shared.finish_save(ticket.run(), cx).unwrap();
                assert!(!shared.dirty());
            });
            (opened, gate)
        })
    }

    /// A book can hold thousands of annotations on the pages out of view.
    #[gpui::test]
    fn a_frame_and_a_pointer_move_read_only_their_pages(cx: &mut gpui::TestAppContext) {
        use crate::pilot_edit::LIVE_WALKS;
        let (dir, view, cx) = editable_tab("settling-pages", cx);
        edit(&view, cx, |edits| {
            edits
                .ink(0, &[vec![[0.1, 0.1], [0.4, 0.2]]], "#ff0000", 3., 1.)
                .unwrap();
            edits
                .ink(3, &[vec![[0.1, 0.1], [0.4, 0.2]]], "#ff0000", 3., 1.)
                .unwrap();
        });
        draw(&view, cx);
        LIVE_WALKS.set(0);
        view.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        view.read_with(cx, |viewer, cx| {
            let doc = viewer.document.as_ref().unwrap();
            assert_eq!(viewer.painted_annotation_pages, [1]);
            let on = |page| doc.painted_on(page).count();
            assert_eq!([on(0), on(1), on(3)], [1, 0, 1]);
            let page = doc.text.placement(1).unwrap().bounds;
            assert!(doc.entity_at(page.origin + point(px(1.), px(1.))).is_none());
            let strings = &cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings;
            assert_eq!(doc.remarks(strings, None).len(), 1);
        });
        assert_eq!(LIVE_WALKS.get(), 0, "no walk over the whole book");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_change_prepared_before_a_save_does_not_fail_it(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("save-older-copy", cx);
        edit(&view, cx, |edits| {
            edits.set_fake_publish_for_test();
            edits
                .ink(0, &[vec![[0.1, 0.1], [0.4, 0.2]]], "#ff0000", 3., 1.)
                .unwrap();
        });
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().cloned().unwrap();
            let mut older = view.read(cx).edit_snapshot().unwrap().1;
            shared.update(cx, |shared, cx| {
                let ticket = shared
                    .begin_save(
                        crate::workspace::document::FailedSave::Save,
                        "rev-1",
                        vec![PAGE; 4].into(),
                        cx,
                    )
                    .unwrap()
                    .unwrap();
                older
                    .ink(0, &[vec![[0.5, 0.5], [0.6, 0.7]]], "#0000ff", 3., 1.)
                    .unwrap();
                shared.set_edits("other-view", older, cx);
                shared.finish_save(ticket.run(), cx).unwrap();
                assert!(!shared.save_failed());
                assert!(shared.dirty(), "the later line still waits for a Save");
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_save_changes_picture_and_overlay_on_one_frame(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("settling-save", cx);
        let (_reader, gate) = save_two(&view, cx);
        let both = vec![Kind::Shape, Kind::TextMarkup];
        draw(&view, cx);
        assert_eq!(frame(&view, cx), ("rev-1".into(), both.clone()));

        gate.send(Ok(())).unwrap();
        draw(&view, cx);
        view.read_with(cx, |viewer, _| {
            assert!(!viewer.reopening());
            assert_ne!(&*viewer.document.as_ref().unwrap().revision, "rev-1");
        });
        assert_eq!(frame(&view, cx), ("rev-1".into(), both));

        view.update(cx, |viewer, _| deliver(viewer));
        let (revision, painted) = frame(&view, cx);
        assert_ne!(revision, "rev-1");
        assert_eq!(painted, vec![]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An assistant turn plans its changes against the content: the user's Save must not look like an edit.
    #[gpui::test]
    fn a_save_leaves_the_content_an_assistant_turn_planned_on(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("settling-content", cx);
        let tab = |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).agent_tab(cx));
        let opened = tab(cx);
        let (_reader, gate) = save_two(&view, cx);
        let saving = tab(cx);
        assert!(saving.reopening);
        assert_ne!(
            saving.content, opened.content,
            "the edits before it are a change"
        );
        gate.send(Ok(())).unwrap();
        draw(&view, cx);
        let saved = tab(cx);
        assert!(!saved.reopening);
        assert_ne!(saved.read, saving.read);
        assert_eq!(saved.content, saving.content);
        // The annotations and labels read again from the saved file say nothing new either.
        view.update(cx, |viewer, cx| {
            let shared = viewer.shared().cloned().unwrap();
            shared.update(cx, |shared, _| {
                let edits = shared.edits.as_mut().unwrap();
                let entities = edits.live().cloned().collect();
                edits.import(entities, "rev-2").unwrap();
                edits.import_metadata(edits.metadata().clone());
            });
        });
        assert_eq!(tab(cx).content, saved.content);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_edit_while_settling_draws_the_live_annotation(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("settling-edit", cx);
        let (_reader, gate) = save_two(&view, cx);
        gate.send(Ok(())).unwrap();
        draw(&view, cx);
        let ids: Vec<String> = view.read_with(cx, |viewer, _| {
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            edits.live().map(|e| e.identity.id.clone()).collect()
        });
        edit(&view, cx, |edits| {
            let patch = json!({"strokeColor": "#00ff00"});
            let Value::Object(patch) = patch else {
                unreachable!()
            };
            edits.update(&ids[0], patch).unwrap();
            edits.remove(&ids[1]).unwrap();
        });
        view.read_with(cx, |viewer, _| {
            let doc = viewer.document.as_ref().unwrap();
            let painted: Vec<_> = doc.painted_annotations().collect();
            assert_eq!(painted.len(), 1);
            assert_eq!(painted[0].fields["strokeColor"], "#00ff00");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_saved_deletion_stays_hidden_until_the_saved_bytes_open(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("settling-delete", cx);
        edit(&view, cx, |edits| {
            edits.set_fake_publish_for_test();
            let square = json!({
                "kind": "shape", "identity": {"id": "square", "pdfRef": "15 0 R"}, "pageIndex": 0,
                "revision": 1, "persistedRevision": 1, "deleted": false, "tool": "rectangle",
                "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                "strokeColor": "#ff0000", "strokeWidth": 2, "fill": null, "opacity": 1
            });
            edits
                .import(vec![serde_json::from_value(square).unwrap()], "rev-1")
                .unwrap();
            edits.remove("square").unwrap();
        });
        let hides = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            view.read_with(cx, |viewer, _| {
                let doc = viewer.document.as_ref().unwrap();
                doc.changed_pages.contains_key(&1)
            })
        };
        assert!(hides(&view, cx));
        let (_reader, gate) = save(&view, cx);
        cx.run_until_parked();
        assert!(hides(&view, cx));
        gate.send(Ok(())).unwrap();
        cx.run_until_parked();
        assert!(!hides(&view, cx));
        let _ = std::fs::remove_dir_all(dir);
    }
}
