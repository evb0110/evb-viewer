use super::*;
use crate::selection::layer::LinkTarget;
use evb_pointer::Source as Pointer;

#[cfg(test)]
mod gesture_tests;

/// A point in the currently painted page. The context menu captures the
/// revision with its page targets when it opens.
pub(super) struct PointHit {
    pub page: usize,
    pub page_point: [f64; 2],
    pub annotation: Option<String>,
    pub selected_text: bool,
    pub link: Option<LinkTarget>,
}

impl Viewer {
    pub(super) fn cancel_pointer(&mut self, cx: &mut Context<Self>) {
        self.cancel_capture(cx);
        self.cancel_annotation();
        self.editor.pen_hover = None;
        self.drag = None;
        if let Some(doc) = &mut self.document {
            doc.text.end();
        }
        cx.notify();
    }

    pub(super) fn cancel_annotation(&mut self) -> bool {
        self.take_eraser().is_some()
            || self.cancel_label()
            || self.take_carry().is_some()
            || self.editor.stroke.take().is_some()
            || self.editor.sketch.take().is_some()
    }

    /// Re-sample against the placement at release, including a wheel scroll
    /// since the last pointer move.
    pub(super) fn release_annotation(
        &mut self,
        position: Point<Pixels>,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.finish_label(position, window, cx)
            || (self.sketch_to(position) && self.sketch_end(cx))
            || (self.stroke_to(position) && self.stroke_end(cx))
            || (self.carry_to(position, shift) && self.drop_carry(cx))
    }

    pub(super) fn point_hit(&self, position: Point<Pixels>) -> Option<PointHit> {
        let doc = self.document.as_ref()?;
        let (page, page_point) = doc.text.pdf_point(position)?;
        let marker = crate::pilot_edit::geometry::marker_point(doc.pages[page - 1], page_point);
        let annotation = doc
            .edits
            .as_ref()
            .and_then(|edits| {
                edits.entity_at(
                    page as u32 - 1,
                    doc.pages[page - 1],
                    marker,
                    doc.annotation_slop(page),
                )
            })
            .map(|entity| entity.identity.id.clone());
        Some(PointHit {
            page,
            page_point,
            annotation,
            selected_text: doc.text.selected_at(position),
            link: doc.text.target_at(position),
        })
    }

    pub(super) fn activate_link(
        &mut self,
        target: LinkTarget,
        source: &str,
        cx: &mut Context<Self>,
    ) {
        use LinkTarget::*;
        let (number, at) = match target {
            External(url) => {
                cx.open_url(url.as_str());
                return;
            }
            Page(number, dest) => {
                let Some(page) = self.pages().get(number - 1) else {
                    return;
                };
                (number, dest.fraction(*page, self.rotation))
            }
            NextPage => (self.page + 1, None),
            PrevPage => (self.page - 1, None),
            FirstPage => (1, None),
            LastPage => (self.pages().len(), None),
        };
        if !(1..=self.pages().len()).contains(&number) {
            return;
        }
        self.input("link", json!({"page":number, (source):true}));
        self.follow_link(number, cx);
        if let (Some(fraction), Some(geometry)) = (at, &self.geometry) {
            let anchor = Anchor {
                affinity: layout::Affinity::Center,
                page_y_fraction: fraction,
                ..Anchor::page_start(self.geometry_page(number))
            };
            self.scroll = geometry.scroll_for_anchor(&anchor, None);
        }
    }

    pub(super) fn primary_pointer<E: InteractiveElement>(area: E, cx: &mut Context<Self>) -> E {
        let mut area = area
            .on_any_mouse_down(cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                let sample = evb_pointer::current();
                let source = sample.source;
                if viewer.editor.eraser.is_some()
                    || (viewer.editor.pen_down() && source != viewer.editor.pointer)
                {
                    return;
                }
                let tablet = cx.global::<Settings>().active.pen_tablet_mode;
                let draw = tablet
                    && source == Pointer::Pen
                    && matches!(
                        viewer.editor.tool,
                        Some(editor::Tool::Draw | editor::Tool::Shape(_))
                    );
                // Xwayland can report the pen barrel as a middle click.
                if (tablet && source == Pointer::Eraser)
                    || (draw && matches!(event.button, MouseButton::Right | MouseButton::Middle))
                {
                    window.prevent_default();
                    window.focus(&viewer.focus, cx);
                    viewer.begin_eraser(event.position, event.button, &sample);
                    cx.notify();
                    return;
                }
                if event.button != MouseButton::Left {
                    if event.button == MouseButton::Right {
                        window.prevent_default();
                        viewer.canvas_context_menu(event.position, window, cx);
                    }
                    return;
                }
                if source == Pointer::Pen && viewer.editor.pointer == Pointer::Touch {
                    viewer.cancel_annotation();
                }
                viewer.editor.pointer = source;
                if let Some(doc) = &mut viewer.document
                    && doc.text.leave_link().is_some()
                {
                    cx.notify();
                }
                if viewer.capture.active() {
                    window.focus(&viewer.focus, cx);
                    viewer.capture.down(event.position);
                    cx.notify();
                    return;
                }
                if viewer.document.is_some() && viewer.scrollbar_down(event.position) {
                    window.focus(&viewer.focus, cx);
                    cx.notify();
                    return;
                }
                let select = tablet && source == Pointer::Mouse && !viewer.editor.composing();
                if !select && viewer.note_pointer(event.position, window, cx) {
                    // The reader's focusable ancestor receives this mouse-down
                    // next. Let the newly opened field keep keyboard focus.
                    window.prevent_default();
                    return;
                }
                window.focus(&viewer.focus, cx);
                if viewer.document.is_none() {
                    return;
                }
                // The wheel's zoom modifier drags out an area (#2510).
                let modifier = if cfg!(target_os = "macos") {
                    event.modifiers.platform
                } else {
                    event.modifiers.control
                };
                if (viewer.editor.image.is_some() || (!draw && !viewer.area_armed && !viewer.hand))
                    && viewer.frame_pointer(event.position)
                {
                    viewer.input("annotation-frame", json!({}));
                } else if !viewer.area_armed
                    && (event.modifiers.shift || modifier)
                    && viewer.toggle_annotation(event.position, cx)
                {
                    viewer.input("annotation-toggle", json!({}));
                } else if viewer.area_armed || modifier {
                    viewer.input("area-start", json!({}));
                    viewer.drag = Some(Drag::Area(event.position, event.position));
                } else if viewer.hand {
                    viewer.wheel.fence();
                    viewer.input("pan-start", json!({}));
                    viewer.drag = Some(Drag::Pan(event.position));
                } else if !select && viewer.sketch_from(event.position) {
                    viewer.input("sketch-start", json!({}));
                } else if !select && viewer.stroke_from(event.position) {
                    viewer.input("stroke-start", json!({}));
                } else if viewer.annotation_pointer(event.position, event.click_count, window, cx) {
                    viewer.input("annotation-carry", json!({}));
                } else {
                    viewer.press_text(event);
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, cx| {
                let sample = evb_pointer::current();
                if viewer.editor.pen_down() && sample.source != viewer.editor.pointer {
                    return;
                }
                if viewer.editor.eraser.is_some() {
                    viewer.erase_to(event.position, &sample);
                    if event.pressed_button.is_none() {
                        viewer.finish_eraser(cx);
                    }
                    cx.notify();
                    return;
                }
                let hover = (matches!(sample.source, Pointer::Pen | Pointer::Eraser)
                    && cx.global::<Settings>().active.pen_tablet_mode)
                    .then_some((event.position, sample.source));
                if viewer.editor.pen_hover != hover {
                    viewer.editor.pen_hover = hover;
                    cx.notify();
                }
                if viewer.capture.active() {
                    if event.dragging() && viewer.capture.drag_to(event.position).is_some() {
                        cx.notify();
                    }
                    return;
                }
                // When capture ended just before mouse-up, the first move
                // without the button is our release. A later up is a no-op.
                let editing = if event.dragging() {
                    viewer.label_to(event.position)
                        || viewer.sketch_to(event.position)
                        || viewer.stroke_to(event.position)
                        || viewer.carry_to(event.position, event.modifiers.shift)
                } else {
                    viewer.release_annotation(event.position, event.modifiers.shift, window, cx)
                };
                if editing {
                    cx.notify();
                    return;
                }
                match viewer.drag {
                    Some(Drag::Thumb(grab)) if event.dragging() => {
                        viewer.drag_thumb(event.position.y, grab);
                        cx.notify();
                    }
                    Some(Drag::Pan(last)) if event.dragging() => {
                        let delta = event.position - last;
                        viewer.scroll_by(
                            -f64::from(f32::from(delta.x)),
                            -f64::from(f32::from(delta.y)),
                        );
                        viewer.drag = Some(Drag::Pan(event.position));
                        cx.notify();
                    }
                    Some(Drag::Area(start, _)) => {
                        viewer.drag = Some(Drag::Area(start, event.position));
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .on_mouse_exit(cx.listener(|viewer, _: &gpui::MouseExitEvent, _, cx| {
                if matches!(
                    evb_pointer::current().source,
                    Pointer::Pen | Pointer::Eraser
                ) && viewer.editor.pen_hover.take().is_some()
                {
                    cx.notify();
                }
            }));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            area = area
                .on_mouse_up(button, cx.listener(Self::end_selection))
                .on_mouse_up_out(button, cx.listener(Self::end_selection));
        }
        area
    }

    fn press_text(&mut self, event: &MouseDownEvent) {
        if self.log.is_some()
            && let Some(hit) = self.point_hit(event.position)
        {
            self.record(json!({"event":"page-pointer","page":hit.page,"point":hit.page_point,
                "annotation":hit.annotation.is_some(),"selected":hit.selected_text,"link":hit.link.is_some()}));
        }
        let Some(document) = &mut self.document else {
            return;
        };
        if event.modifiers.shift {
            document.text.shift_click(event.position);
        } else {
            document.text.begin(event.position, event.click_count);
        }
        if document.text.dragging() {
            self.wheel.fence();
        }
    }

    pub(super) fn release_text(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(doc) = &mut self.document else {
            return;
        };
        if !doc.text.dragging() {
            return;
        }
        if let Some(key) = doc.text.release(position)
            && let Some(target) = doc.text.link_target(key)
        {
            self.activate_link(target, "pointer", cx);
        }
        cx.notify();
    }

    /// Page elements only get moves inside their bounds. Watch the window
    /// for text drags and pen hover crossing the edge.
    pub(super) fn text_pointer(&self, window: &mut Window, entity: &gpui::Entity<Self>) {
        let (Some(doc), Some(area)) = (&self.document, &self.page_hitbox) else {
            return;
        };
        if self.hand || self.capture.active() || self.area_armed || self.drag.is_some() {
            return;
        }
        let cursor = doc.text.cursor(window.mouse_position());
        window.set_cursor_style(cursor, area);
        let bounds = area.bounds;
        let viewer = entity.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if !phase.capture() {
                return;
            }
            viewer.update(cx, |viewer, cx| {
                let inside = bounds.contains(&event.position);
                if !inside && viewer.editor.pen_hover.take().is_some() {
                    cx.notify();
                }
                let Some(doc) = &mut viewer.document else {
                    return;
                };
                if doc.text.dragging() {
                    if !event.dragging() {
                        doc.text.end();
                    } else if inside {
                        doc.text.extend(event.position);
                    }
                    cx.notify();
                } else if inside && doc.text.cursor(event.position) != cursor {
                    cx.notify();
                }
            });
        });
    }

    pub(super) fn scroll_selection(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(doc) = &mut self.document else {
            return;
        };
        let dy = doc.text.drag_edge(bounds, window.mouse_position());
        if dy != 0. {
            let was = (self.page, self.scroll);
            self.scroll_by(0., dy);
            if was != (self.page, self.scroll) {
                window.request_animation_frame();
            }
        }
    }
}

#[cfg(test)]
mod pointer_tests {
    use super::super::{Viewer, tab::tests::editable_tab};
    use crate::selection::tests::linked_page;
    use gpui::{Entity, Modifiers, MouseButton, VisualTestContext, point, px};
    use serde_json::json;

    fn mount(
        view: &Entity<Viewer>,
        cx: &mut VisualTestContext,
        link: bool,
    ) -> [gpui::Point<gpui::Pixels>; 2] {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                let place = doc.text.placement(1).unwrap();
                let annotations = if link {
                    json!([{"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1]}])
                } else {
                    json!([])
                };
                doc.text = linked_page(annotations);
                doc.text.place(std::iter::once(place));
                cx.notify();
                let [a, _, _, d, x, y] = place.matrix;
                [110., 130.].map(|u| point(px((a * u + x) as f32), px((d * 700. + y) as f32)))
            })
        })
    }

    #[gpui::test]
    fn a_note_on_selected_text_opens_its_markup_and_cancel_keeps_the_highlight(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{catalog::Command, commands::Action};
        let (dir, view, cx) = editable_tab("selection-note", cx);
        let [start, end] = mount(&view, cx, false);
        cx.run_until_parked();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.platform(Action::Reader(Command::QuickNote), window, cx);
                let note = viewer
                    .editor
                    .note_draft(cx)
                    .expect("comment on the selection");
                assert!(note.markup_comment());
                viewer.cancel_note(window, cx);
                let (_, edits) = viewer.edit_snapshot().unwrap();
                assert_eq!(edits.live().count(), 1);
                assert_eq!(edits.get(note.id()).unwrap().fields["subtype"], "Highlight");
                assert!(viewer.edit_selected(window, cx));
                assert_eq!(viewer.editor.note_draft(cx).unwrap().id(), note.id());
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn drag_from_a_link_selects_and_a_click_activates_only_on_release(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("link-drag", cx);
        let [start, end] = mount(&view, cx, true);
        cx.run_until_parked();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.update(|_, cx| assert_eq!(view.read(cx).page, 1, "navigation on press"));
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.document.as_ref().unwrap().text.copy_text(), "😀");
        });
        cx.simulate_click(start, Modifiers::none());
        cx.update(|_, cx| assert_eq!(view.read(cx).page, 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn holding_past_the_page_area_scrolls_until_release(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("edge-scroll", cx);
        let [start, _] = mount(&view, cx, false);
        cx.run_until_parked();
        let edge = cx.update(|_, cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds.bottom());
        let outside = point(start.x, edge + px(45.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::none());
        cx.update(|window, _| window.refresh());
        let first = cx.read(|cx| view.read(cx).scroll.top);
        assert!(first > 0.);
        cx.update(|window, _| window.refresh());
        let next = cx.read(|cx| view.read(cx).scroll.top);
        assert!(next > first);
        cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
        assert_eq!(cx.read(|cx| view.read(cx).scroll.top), next);
        cx.update(|window, _| window.refresh());
        assert_eq!(cx.read(|cx| view.read(cx).scroll.top), next);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn shift_click_uses_the_last_anchor(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("shift-click", cx);
        let [start, end] = mount(&view, cx, false);
        cx.run_until_parked();
        cx.simulate_click(start, Modifiers::none());
        cx.simulate_click(
            end,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).document.as_ref().unwrap().text.copy_text(),
                "😀"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use crate::selection::tests::linked_page;

    #[gpui::test]
    fn a_named_link_lands_at_the_pdf_coordinate_during_a_coast(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut text = linked_page(json!([
                {"subtype":"Link","id":"name","rect":[100,680,150,720],"dest":"anchor"}
            ]));
            text.request(2, 1);
            text.receive(
                2,
                2,
                PageData::decode(json!({
                    "kind":"destination", "destination":[2,{"name":"XYZ"},null,594,null]
                })),
            );
            viewer.document.as_mut().unwrap().text = text;
            let packet = ScrollEvent {
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-20.))),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Touch,
                ..Default::default()
            };
            viewer.on_wheel(&packet, cx);
            let hit = viewer.point_hit(point(px(120.), px(92.))).unwrap();
            assert_eq!((hit.page, hit.page_point), (1, [120., 700.]));
            viewer.activate_link(hit.link.unwrap(), "pointer", cx);
            let geometry = viewer.geometry.as_ref().unwrap();
            let rect = geometry.page_rects[2];
            assert!((viewer.scroll.top - (rect.top + rect.height * 0.25)).abs() < 0.01);
            let landing = viewer.scroll;
            viewer.on_wheel(&packet, cx);
            assert_eq!(viewer.scroll, landing);
        });
    }

    #[gpui::test]
    fn link_actions_use_the_active_page_and_a_normalized_url(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.jump(2);
            for (target, page) in [
                (LinkTarget::NextPage, 3),
                (LinkTarget::PrevPage, 2),
                (LinkTarget::LastPage, 4),
                (LinkTarget::FirstPage, 1),
            ] {
                viewer.activate_link(target, "keyboard", cx);
                assert_eq!(viewer.page, page);
            }
            let text = linked_page(json!([
                {"subtype":"Link","id":"uri","rect":[100,680,150,720],"url":" HTTP://EXAMPLE.INVALID:80/a b "}
            ]));
            viewer.activate_link(
                text.target_at(point(px(120.), px(92.))).unwrap(),
                "a11y",
                cx,
            );
        });
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://example.invalid/a%20b")
        );
    }
}
