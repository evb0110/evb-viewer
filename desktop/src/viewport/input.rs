use super::*;

impl Viewer {
    pub(super) fn press_text(&mut self, event: &MouseDownEvent) {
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
            && let Some(page) = doc.text.link_target(key)
        {
            self.input("link", json!({"page":page}));
            self.follow_link(page, cx);
        }
        cx.notify();
    }

    /// Page elements only get moves inside their bounds. Watch the window
    /// for the remainder of a text drag, including moves past the edge.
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
                let Some(doc) = &mut viewer.document else {
                    return;
                };
                if doc.text.dragging() {
                    if !event.dragging() {
                        doc.text.end();
                    } else if bounds.contains(&event.position) {
                        doc.text.extend(event.position);
                    }
                    cx.notify();
                } else if bounds.contains(&event.position)
                    && doc.text.cursor(event.position) != cursor
                {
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
