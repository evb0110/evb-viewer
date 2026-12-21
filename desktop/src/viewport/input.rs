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
