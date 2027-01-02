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
    /// Ends every pointer gesture of this tab without committing it. Its release can go
    /// to another window or to the lock screen, and a later click must not finish it.
    /// Panel edges end their own drag (`ui::Sash`).
    pub(super) fn cancel_pointer(&mut self, cx: &mut Context<Self>) {
        self.release_held_picture(cx);
        self.form_press = None;
        self.cancel_capture(cx);
        self.cancel_crop_drag();
        self.link_tab_press = None;
        self.cancel_annotation();
        self.editor.pen_hover = None;
        self.drag = None;
        if let Some(doc) = &mut self.document {
            doc.text.end();
        }
        self.scan_cancel_pointer();
        self.rail.cancel_drag();
        self.cancel_bookmark_drag(cx);
        self.cancel_combine_drag();
        self.release_note_window();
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
            || (self.carry_to(position, shift) && self.drop_carry(window, cx))
    }

    pub(super) fn point_hit(&self, position: Point<Pixels>) -> Option<PointHit> {
        let doc = self.document.as_ref()?;
        let (page, page_point) = doc.text.pdf_point(position)?;
        let annotation = doc
            .entity_at_with_selection(position, &self.editor.selected)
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
        if let LinkTarget::External(url) = target {
            cx.open_url(url.as_str());
            return;
        }
        if let LinkTarget::Attachment(at, _) = target {
            return self.save_attachments(Some(at), cx);
        }
        let Some(anchor) = self.link_place(target) else {
            return;
        };
        self.input("link", json!({"page":anchor.page, (source):true}));
        self.explicit_anchor(anchor, None, cx);
        cx.notify();
    }

    fn link_place(&self, target: LinkTarget) -> Option<NavigationTarget> {
        use LinkTarget::*;
        let number = match target {
            External(_) | Attachment(..) => return None,
            Page(number, dest) => return self.pdf_anchor(number, dest, None),
            NextPage => self.page + 1,
            PrevPage => self.page.checked_sub(1)?,
            FirstPage => 1,
            LastPage => self.pages().len(),
        };
        (1..=self.pages().len())
            .contains(&number)
            .then(|| Anchor::page_start(number).into())
    }

    /// The release of a middle or Cmd/Ctrl click on a link inside the document: another tab
    /// opens at its destination and this one stays. A drag is not a click.
    pub(super) fn release_link_tab(
        &mut self,
        event: &gpui::MouseUpEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((target, button, down)) = self.link_tab_press.take() else {
            return false;
        };
        let moved = event.position - down;
        if event.button != button || f32::from(moved.x).hypot(f32::from(moved.y)) > 8.0 {
            return false;
        }
        let Some(anchor) = self.link_place(target) else {
            return false;
        };
        let path = self.document.as_ref().map(|doc| doc.grant.path.clone());
        let mut view = self.capture_view();
        let number = anchor.page;
        view.go_to(anchor.anchor);
        self.input("link", json!({"page": number, "newTab": true}));
        cx.emit(super::TabEvent::OpenView {
            document: self.shared().cloned(),
            path,
            view: Box::new(view),
        });
        true
    }

    fn consume_held_page_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A zoom or same-page jump keeps marks and text under the shown picture.
        let Some(hold) = self
            .page_turn_hold
            .as_ref()
            .filter(|hold| !hold.interactive())
        else {
            return false;
        };
        let on_held = self
            .page_hitbox
            .as_ref()
            .is_some_and(|hit| hit.bounds.contains(&event.position))
            && hold.frame.pages.iter().any(|b| b.contains(&event.position));
        let on_target = self
            .document
            .as_ref()
            .and_then(|doc| doc.text.pdf_point(event.position))
            .is_some();
        if !on_held && !on_target {
            return false;
        }
        self.clear_page_turn_hold();
        self.link_tab_press = None;
        self.drag = Some(Drag::HeldPage(event.button));
        window.prevent_default();
        cx.notify();
        true
    }

    pub(super) fn primary_pointer<E: InteractiveElement>(area: E, cx: &mut Context<Self>) -> E {
        let mut area = area
            .capture_any_mouse_down(cx.listener(|viewer, _, _, _| {
                if let Some(hold) = viewer.page_turn_hold.as_mut() {
                    hold.pressed = hold.interactive();
                }
            }))
            .capture_any_mouse_up(cx.listener(|viewer, _, _, cx| viewer.release_held_picture(cx)))
            .on_any_mouse_down(cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                // The Start page and its Settings and Combine pages cover the
                // canvas. A press on one of their fields leaves the keyboard there.
                if viewer.tab.context.switching
                    || viewer.document.is_none()
                    || viewer.is_settings_page()
                    || viewer.is_combine_page()
                {
                    return;
                }
                let sample = evb_pointer::current();
                let source = sample.source;
                // A pen can supersede a tentative finger mark. Every other
                // press waits for the current annotation to end.
                if viewer.editor.annotation_button().is_some() {
                    if viewer.editor.pointer == Pointer::Touch
                        && source == Pointer::Pen
                        && event.button == MouseButton::Left
                    {
                        viewer.cancel_annotation();
                    } else {
                        return;
                    }
                }
                if viewer.deciding_close().is_none() {
                    crate::workspace::session::call_off_close(Some(window), cx);
                }
                // This press can change the selection a typed value belongs to.
                viewer.commit_inline_editors(window, cx);
                if let Some(Drag::HeldPage(button)) = viewer.drag {
                    if event.button != button {
                        return;
                    }
                    viewer.drag = None;
                }
                viewer.form_press = None;
                viewer.take_in_hand(source, cx);
                if matches!(source, Pointer::Pen | Pointer::Eraser)
                    && viewer
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.text.pdf_point(event.position).is_some())
                {
                    viewer.pen_touched(cx);
                }
                let tool = viewer.tool_for(source, cx);
                let tablet = cx.global::<Settings>().active.pen_tablet_mode;
                let draw = tablet
                    && source == Pointer::Pen
                    && matches!(tool, Some(editor::Tool::Draw | editor::Tool::Shape(_)));
                // Xwayland can report the pen barrel as a middle click.
                if (tablet && source == Pointer::Eraser)
                    || (draw && matches!(event.button, MouseButton::Right | MouseButton::Middle))
                {
                    if viewer.consume_held_page_press(event, window, cx) {
                        return;
                    }
                    window.prevent_default();
                    window.focus(&viewer.focus, cx);
                    if viewer.finish_image(true, cx) {
                        viewer.begin_eraser(event.position, event.button, &sample);
                    }
                    cx.notify();
                    return;
                }
                let modifier = if cfg!(target_os = "macos") {
                    event.modifiers.platform
                } else {
                    event.modifiers.control
                };
                let opens_tab = event.button == MouseButton::Middle
                    || (event.button == MouseButton::Left
                        && modifier
                        && !event.modifiers.shift
                        && !viewer.hand
                        && tool.is_none());
                viewer.link_tab_press = viewer
                    .document
                    .as_ref()
                    .filter(|_| opens_tab)
                    .and_then(|doc| doc.text.target_at(event.position))
                    .filter(|target| !matches!(target, LinkTarget::External(_)))
                    .map(|target| (target, event.button, event.position));
                if event.button == MouseButton::Middle {
                    if !window.default_prevented()
                        && !viewer.capture.active()
                        && viewer.drag.is_none()
                    {
                        window.prevent_default();
                        window.focus(&viewer.focus, cx);
                        viewer.input("pan-start", json!({"middle": true}));
                        viewer.drag = Some(Drag::Pan(
                            event.position,
                            MouseButton::Middle,
                            event.position,
                        ));
                        cx.notify();
                    }
                    return;
                }
                if event.button != MouseButton::Left {
                    if event.button == MouseButton::Right {
                        window.prevent_default();
                        viewer.canvas_context_menu(event.position, window, cx);
                    }
                    return;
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
                if viewer.scrollbar_down(event.position) {
                    window.focus(&viewer.focus, cx);
                    cx.notify();
                    return;
                }
                if !viewer.hand && viewer.consume_held_page_press(event, window, cx) {
                    return;
                }
                if (tool.is_some() || viewer.editor.composing())
                    && viewer.note_pointer(event.position, event.modifiers.shift, window, cx)
                {
                    // The reader's focusable ancestor receives this mouse-down
                    // next. Let the newly opened field keep keyboard focus.
                    window.prevent_default();
                    return;
                }
                // The text of the page can be selected and copied while a note stays open.
                if !modifier && viewer.text_beside_note(event.position) {
                    window.focus(&viewer.focus, cx);
                    viewer.press_text(event, cx);
                    cx.notify();
                    return;
                }
                window.focus(&viewer.focus, cx);
                let on_note_marker = !tool.is_some_and(editor::Tool::markup)
                    && viewer
                        .document
                        .as_ref()
                        .and_then(|doc| doc.note_entity_at(event.position))
                        .is_some();
                let placing = viewer.editor.image.is_some();
                let form_press = viewer
                    .document
                    .as_ref()
                    .filter(|doc| {
                        tool.is_none()
                            && !placing
                            && viewer.area.is_none()
                            && !modifier
                            && !event.modifiers.shift
                            && doc.text.form_field_at(event.position)
                            && doc.text.target_at(event.position).is_none()
                            && doc
                                .entity_at_with_selection(event.position, &viewer.editor.selected)
                                .is_none()
                    })
                    .map(|doc| (doc.id, event.position));
                // The wheel's zoom modifier drags out an area (#2510).
                if viewer.area.is_none()
                    && (placing || (!draw && !viewer.hand))
                    && viewer.frame_pointer(event.position)
                {
                    viewer.input("annotation-frame", json!({}));
                } else if placing && viewer.area.is_none() && !viewer.hand && !modifier {
                    // Beside the picture, as beside an open label. Panning and zooming leave it.
                    viewer.finish_image(true, cx);
                } else if !placing
                    && viewer.area.is_none()
                    && (event.modifiers.shift || modifier)
                    && viewer.toggle_annotation(event.position, window, cx)
                {
                    viewer.input("annotation-toggle", json!({}));
                } else if viewer.area.is_some() || modifier {
                    viewer.input("area-start", json!({}));
                    viewer.drag = Some(Drag::Area(event.position, event.position));
                } else if viewer.hand
                    && !placing
                    && on_note_marker
                    && viewer.annotation_pointer(event.position, event.click_count, window, cx)
                {
                    viewer.input("annotation-carry", json!({}));
                } else if viewer.hand {
                    viewer.form_press = form_press;
                    viewer.dismiss_note_tooltip(window, cx);
                    viewer.input("pan-start", json!({}));
                    viewer.drag =
                        Some(Drag::Pan(event.position, MouseButton::Left, event.position));
                } else if tool.is_some() && viewer.sketch_from(event.position) {
                    viewer.input("sketch-start", json!({}));
                } else if tool.is_some() && viewer.stroke_from(event.position) {
                    viewer.input("stroke-start", json!({}));
                } else if !tool.is_some_and(editor::Tool::markup)
                    && viewer.annotation_pointer(event.position, event.click_count, window, cx)
                {
                    viewer.input("annotation-carry", json!({}));
                } else {
                    viewer.form_press = form_press;
                    viewer.press_text(event, cx);
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button.is_none() {
                    viewer.release_held_picture(cx);
                }
                if matches!(viewer.drag, Some(Drag::HeldPage(_))) {
                    return;
                }
                let sample = evb_pointer::current();
                if viewer
                    .editor
                    .foreign_annotation_event(sample.source, event.pressed_button)
                {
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
                    let pane = viewer.page_area();
                    if event.dragging()
                        && viewer
                            .capture
                            .drag_to(event.position.clamp(&pane.origin, &pane.bottom_right()))
                            .is_some()
                    {
                        cx.notify();
                    }
                    return;
                }
                // Middle-button pan runs independently of left-button annotation tools.
                if let Some(Drag::Pan(last, MouseButton::Middle, start)) = viewer.drag {
                    if event.pressed_button == Some(MouseButton::Middle) {
                        let delta = event.position - last;
                        viewer.scroll_by(
                            -f64::from(f32::from(delta.x)),
                            -f64::from(f32::from(delta.y)),
                        );
                        viewer.drag = Some(Drag::Pan(event.position, MouseButton::Middle, start));
                    } else {
                        viewer.drag = None;
                    }
                    cx.notify();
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
                    if event.dragging() {
                        viewer.sync_carry_scroll(event.position, event.modifiers.shift, cx);
                    }
                    cx.notify();
                    return;
                }
                match viewer.drag {
                    Some(Drag::Thumb(axis, grab)) if event.dragging() => {
                        viewer.drag_thumb(event.position, axis, grab);
                        cx.notify();
                    }
                    Some(Drag::Pan(last, button, start)) => {
                        if event.pressed_button == Some(button) {
                            viewer.note_motion("hand");
                            let delta = event.position - last;
                            viewer.scroll_by(
                                -f64::from(f32::from(delta.x)),
                                -f64::from(f32::from(delta.y)),
                            );
                            viewer.drag = Some(Drag::Pan(event.position, button, start));
                        } else {
                            viewer.drag = None;
                        }
                        cx.notify();
                    }
                    // The button went up where no one could tell us.
                    Some(Drag::Thumb(..) | Drag::Area(..)) if !event.dragging() => {
                        viewer.drag = None;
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
                viewer.note_tooltip_leave(cx);
                viewer.link_tip_leave(cx);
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

    /// Whether a press here is on page text, with a note open and nothing else to do.
    fn text_beside_note(&self, position: Point<Pixels>) -> bool {
        self.editor.composing_sticky_note()
            && self.editor.tool.is_none()
            && !self.editor.busy()
            && !self.hand
            && self.area.is_none()
            && self.document.as_ref().is_some_and(|doc| {
                doc.note_entity_at(position).is_none()
                    && doc.text.cursor(position) == gpui::CursorStyle::IBeam
            })
    }

    fn press_text(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.link_tip.close();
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
        if !document.text.dragging() && event.click_count > 1 {
            // Double and triple clicks select the word or line on press.
            self.apply_armed_markup(cx);
        }
    }

    pub(super) fn release_text(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let marks = self
            .tool_for(self.editor.pointer, cx)
            .is_some_and(editor::Tool::markup);
        let Some(doc) = &mut self.document else {
            return;
        };
        if !doc.text.dragging() {
            return;
        }
        let link = doc.text.release(position);
        if marks {
            self.apply_armed_markup(cx);
        } else if let Some(key) = link
            && let Some(target) = doc.text.link_target(key)
        {
            self.activate_link(target, "pointer", cx);
        }
        cx.notify();
    }

    pub(super) fn page_cursor_at(
        &self,
        position: Point<Pixels>,
        cx: &gpui::App,
    ) -> gpui::CursorStyle {
        if let Some(cursor) = self.gesture_cursor() {
            return cursor;
        }
        let Some(doc) = &self.document else {
            return if self.hand {
                gpui::CursorStyle::OpenHand
            } else {
                gpui::CursorStyle::Arrow
            };
        };
        if self.scrollbar_at(position).is_some() {
            return gpui::CursorStyle::Arrow;
        }
        let tool = self.tool_in_hand(cx);
        // The same order as a press: the frame first, then a note's marker.
        // A hovering pen draws over a frame.
        let inks = self.editor.pen_hover.is_some()
            && matches!(tool, Some(editor::Tool::Draw | editor::Tool::Shape(_)));
        if (self.editor.image.is_some() || (!self.hand && !inks))
            && let Some(cursor) = self.frame_cursor(position)
        {
            return cursor;
        }
        if !tool.is_some_and(editor::Tool::markup) && doc.note_entity_at(position).is_some() {
            return gpui::CursorStyle::PointingHand;
        }
        if self.hand {
            return gpui::CursorStyle::OpenHand;
        }
        if let Some(tool) = tool {
            // A press beside an inline text box finishes it before placing anything.
            return if self.editor.label_draft().is_some() || self.editor.busy() {
                gpui::CursorStyle::Arrow
            } else if doc.text.pdf_point(position).is_some() {
                tool.cursor()
            } else {
                doc.text.cursor(position)
            };
        }
        if let Some(entity) = doc.entity_at_with_selection(position, &self.editor.selected) {
            let markup = entity.kind == crate::history::annotations::Kind::TextMarkup;
            let selected = self.editor.selected.contains(&entity.identity.id);
            if selected && (markup || crate::pilot_edit::kinds::movable(entity)) {
                return gpui::CursorStyle::OpenHand;
            }
            // A press on unselected markup starts a text selection.
            if !markup {
                return gpui::CursorStyle::PointingHand;
            }
        }
        doc.text.cursor(position)
    }

    /// The cursor the text boxes of the frame on screen give.
    fn text_cursor_at(&self, position: Point<Pixels>) -> gpui::CursorStyle {
        if (self.text_hitboxes.iter()).any(|text| text.bounds.contains(&position)) {
            gpui::CursorStyle::IBeam
        } else {
            gpui::CursorStyle::Arrow
        }
    }

    /// Page elements only get moves inside their bounds. Watch the window
    /// for text drags, note-marker hover tooltips, cursor changes and pen hover crossing the edge.
    pub(super) fn text_pointer(
        &self,
        window: &mut Window,
        entity: &gpui::Entity<Self>,
        held: bool,
        cx: &gpui::App,
    ) {
        let Some(area) = &self.page_hitbox else {
            return;
        };
        if let Some(cursor) = self.gesture_cursor() {
            #[expect(clippy::disallowed_methods, reason = "document: cursor")]
            window.set_window_cursor_style(cursor);
        }
        let Some(doc) = &self.document else { return };
        if self.capture.active() || self.area.is_some() {
            return;
        }
        let shown = self.page_cursor.get();
        if held || matches!(self.drag, Some(Drag::HeldPage(_))) {
            if let Some(cursor) = shown {
                #[expect(clippy::disallowed_methods, reason = "document: cursor")]
                window.set_cursor_style(cursor, area);
            }
            return;
        }
        if self.drag.is_some() && self.form_press.is_none() {
            return;
        }
        let position = (doc.text.pressed_link()).unwrap_or_else(|| window.mouse_position());
        let mut cursor = self.page_cursor_at(position, cx);
        if matches!(cursor, gpui::CursorStyle::Arrow | gpui::CursorStyle::IBeam)
            && doc.text.cursor_pending(position, self.page)
        {
            cursor = shown.unwrap_or(cursor);
        }
        // The text has its own cursor in this frame unless something over it decides here.
        let text = self.text_cursor_at(position);
        let over_text = text == cursor;
        if self.drag.is_none() {
            let boxes = self.text_hitboxes.iter().filter(|_| over_text);
            let under = if over_text {
                gpui::CursorStyle::Arrow
            } else {
                cursor
            };
            let areas = std::iter::once((under, area));
            for (style, area) in areas.chain(boxes.map(|text| (gpui::CursorStyle::IBeam, text))) {
                #[expect(clippy::disallowed_methods, reason = "document: cursor")]
                window.set_cursor_style(style, area);
            }
            self.page_cursor.set(Some(cursor));
        }
        let bounds = area.bounds;
        let viewer = entity.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if !phase.capture() {
                return;
            }
            viewer.update(cx, |viewer, cx| {
                if let Some((_, start)) = viewer.form_press {
                    let moved = event.position - start;
                    if event.pressed_button != Some(MouseButton::Left)
                        || f32::from(moved.x).hypot(f32::from(moved.y)) >= annotations::DRAG_START
                    {
                        viewer.form_press = None;
                    }
                }
                if viewer.drag.is_some() {
                    return;
                }
                viewer.take_in_hand(evb_pointer::current().source, cx);
                let inside = bounds.contains(&event.position);
                if !inside {
                    viewer.note_tooltip_leave(cx);
                    viewer.link_tip_leave(cx);
                    if viewer.editor.pen_hover.take().is_some() {
                        cx.notify();
                    }
                } else {
                    viewer.note_tooltip_hover(event.position, window, cx);
                    viewer.link_tip_hover(event.position, event.dragging(), window, cx);
                }
                let dragging_text = viewer
                    .document
                    .as_ref()
                    .is_some_and(|doc| doc.text.dragging());
                if dragging_text {
                    if let Some(doc) = &mut viewer.document {
                        if !event.dragging() {
                            doc.text.end();
                        } else if inside {
                            doc.text.extend(event.position);
                        }
                    }
                    cx.notify();
                } else if inside {
                    let wanted = viewer.page_cursor_at(event.position, cx);
                    let shown = if over_text {
                        viewer.text_cursor_at(event.position)
                    } else {
                        cursor
                    };
                    viewer.page_cursor.set((wanted == shown).then_some(wanted));
                    if wanted != shown {
                        cx.notify();
                    }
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
                    json!([{"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1,{"name":"XYZ"},459,594,null]}])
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

    /// The cursor on screen after a paint. No request means the arrow.
    fn shown(cx: &mut VisualTestContext) -> String {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        on_screen(cx)
    }

    fn on_screen(cx: &mut VisualTestContext) -> String {
        cx.read(|cx| {
            let state = cx.debug_state();
            let cursor = state["windows"][0]["cursor_style"].as_str();
            cursor.unwrap_or("Arrow").to_owned()
        })
    }

    #[gpui::test]
    fn the_cursor_changes_on_and_off_text_without_a_redraw(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("text-cursor", cx);
        let [text, _] = mount(&view, cx, false);
        let blank = view.read_with(cx, |viewer, _| {
            let place = viewer.document.as_ref().unwrap().text.placement(1);
            let [a, _, _, d, x, y] = place.unwrap().matrix;
            point(px((a * 300. + x) as f32), px((d * 300. + y) as f32))
        });
        cx.simulate_mouse_move(blank, None, Modifiers::none());
        assert_eq!(shown(cx), "Arrow");
        let drawn = view.read_with(cx, |viewer, _| viewer.render_count());
        for (spot, cursor) in [(text, "IBeam"), (blank, "Arrow"), (text, "IBeam")] {
            cx.simulate_mouse_move(spot, None, Modifiers::none());
            assert_eq!(on_screen(cx), cursor);
        }
        view.read_with(cx, |viewer, _| assert_eq!(viewer.render_count(), drawn));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_link_click_keeps_the_hand_until_the_new_page_has_its_cursor(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::{layer::Layer, layer::PageData, tests::inventory_partial};
        use crate::viewport::{Zoom, layout::ViewMode, tests::deliver_tiles};
        let left = MouseButton::Left;
        let mut wrong = Vec::new();
        // Whether the old page is held first, whether the pointer is on the link's text or on its
        // padding, and whether it moves away before the new page is read.
        for (held, on_text, moves) in [
            (true, true, false),
            (true, false, false),
            (false, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            let case = format!("held {held}, on text {on_text}, moves {moves}");
            let (dir, view, cx) = editable_tab("link-cursor", cx);
            let mut generation = 1000;
            let pages: &[usize] = if held { &[1] } else { &[2, 1] };
            view.update(cx, |viewer, _| {
                viewer.view_mode = ViewMode::Single;
                viewer.continuous = false;
                viewer.zoom = Zoom::FitHeight;
            });
            for &page in pages {
                view.update(cx, |viewer, _| viewer.jump(page));
                shown(cx);
                view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
                shown(cx);
            }
            let [text, _] = mount(&view, cx, true);
            let place = view.read_with(cx, |viewer, _| {
                viewer.document.as_ref().unwrap().text.placement(1).unwrap()
            });
            let at = |u: f64, v: f64| {
                let [a, _, _, d, x, y] = place.matrix;
                point(px((a * u + x) as f32), px((d * v + y) as f32))
            };
            let (padding, blank) = (at(110., 682.), at(300., 300.));
            let spot = if on_text { text } else { padding };

            cx.simulate_mouse_move(spot, None, Modifiers::none());
            let mut seen = vec![shown(cx)];
            cx.simulate_mouse_down(spot, left, Modifiers::none());
            seen.push(shown(cx));
            cx.simulate_mouse_up(spot, left, Modifiers::none());
            seen.push(shown(cx));
            view.update(cx, |viewer, _| {
                assert_eq!(viewer.page, 2, "{case}");
                assert_eq!(viewer.page_turn_hold.is_some(), held, "{case}");
                deliver_tiles(viewer, &mut generation);
                let text = &mut viewer.document.as_mut().unwrap().text;
                *text = Layer::default();
                text.place(std::iter::once(crate::selection::layer::Placement {
                    number: 2,
                    ..place
                }));
            });
            seen.push(shown(cx));
            if moves {
                cx.simulate_mouse_move(blank, None, Modifiers::none());
                seen.push(shown(cx));
            }
            for read in 1..=3 {
                view.update(cx, |viewer, cx| {
                    assert!(viewer.page_turn_hold.is_none(), "{case}");
                    let text = &mut viewer.document.as_mut().unwrap().text;
                    assert!(text.request(read, 2).is_some(), "{case}: read {read}");
                    let data = match read {
                        1 => Some(PageData::Text(inventory_partial())),
                        2 => Some(PageData::Structure(None)),
                        _ => PageData::decode(json!({"kind":"annotations","annotations":[]})),
                    };
                    text.receive(read, data);
                    cx.notify();
                });
                seen.push(shown(cx));
            }
            seen.dedup();
            let last = if on_text && !moves { "IBeam" } else { "Arrow" };
            if seen != ["PointingHand", last] {
                wrong.push((case, seen));
            }
            // `shown` reads the first window.
            cx.update(|window, _| window.remove_window());
            cx.run_until_parked();
            let _ = std::fs::remove_dir_all(dir);
        }

        // A drag that starts on the link selects, and only then shows the text cursor.
        let (dir, view, cx) = editable_tab("link-drag-cursor", cx);
        let [start, end] = mount(&view, cx, true);
        cx.simulate_mouse_move(start, None, Modifiers::none());
        let mut seen = vec![shown(cx)];
        cx.simulate_mouse_down(start, left, Modifiers::none());
        for to in [start, start + point(px(3.), px(0.)), end] {
            cx.simulate_mouse_move(to, left, Modifiers::none());
            seen.push(shown(cx));
        }
        cx.simulate_mouse_up(end, left, Modifiers::none());
        if seen != ["PointingHand", "PointingHand", "PointingHand", "IBeam"] {
            wrong.push(("drag".to_owned(), seen));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        view.read_with(cx, |viewer, _| {
            assert_eq!(viewer.page, 1);
            assert!(viewer.document.as_ref().unwrap().text.has_selection());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn screen_reader_selection_releases_the_focused_link(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("accessible-link", cx);
        let [point, _] = mount(&view, cx, true);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                let id = doc.id;
                let key = doc.text.link_key(point).expect("placed link");
                doc.text.focus_link(key);
                let (run, data) =
                    crate::selection::tests::first_character_action(accesskit::NodeId(1));
                viewer.select_page_text(id, &[run], Some(&data), window, cx);
                let text = &viewer.document.as_ref().unwrap().text;
                assert!(!text.copy_text().is_empty());
                assert_eq!(text.focused_link(), None);
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn screen_reader_armed_markup_commits_the_selected_passage(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::Action::*;
        let (dir, view, cx) = editable_tab("accessible-armed", cx);
        for (action, subtype) in [
            (Highlight, "Highlight"),
            (Underline, "Underline"),
            (StrikeOut, "StrikeOut"),
            (Squiggly, "Squiggly"),
        ] {
            mount(&view, cx, false);
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    let id = v.document.as_ref().unwrap().id;
                    let (run, action_data) =
                        crate::selection::tests::first_character_action(accesskit::NodeId(1));
                    v.platform(action, window, cx);
                    let mut caret = action_data.clone();
                    if let accesskit::ActionData::SetTextSelection(range) = &mut caret {
                        range.focus = range.anchor;
                    }
                    v.select_page_text(id, std::slice::from_ref(&run), Some(&caret), window, cx);
                    assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 0);
                    v.select_page_text(id, &[run], Some(&action_data), window, cx);
                    let (_, edits) = v.edit_snapshot().unwrap();
                    assert_eq!(
                        edits
                            .live()
                            .next()
                            .expect("armed selection writes markup")
                            .fields["subtype"],
                        subtype
                    );
                    assert!(!action.state(v.focus_state(window, cx)).selected);
                    v.history(false, cx);
                })
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_pan_back_to_the_field_or_escape_during_a_press_is_not_a_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("form-drag", cx);
        let [start, away] = mount(&view, cx, false);
        view.update(cx, |viewer, cx| {
            viewer.hand = true;
            let doc = viewer.document.as_mut().unwrap();
            let place = doc.text.placement(1).unwrap();
            doc.text = linked_page(
                json!([{"subtype":"Widget","fieldType":"Tx","rect":[100,680,150,720]}]),
            );
            doc.text.place(std::iter::once(place));
            cx.notify();
        });
        cx.run_until_parked();
        for escape in [false, true] {
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            assert!(view.read_with(cx, |viewer, _| viewer.form_press.is_some()));
            if escape {
                cx.simulate_keystrokes("escape");
            } else {
                cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::none());
                cx.simulate_mouse_move(start, MouseButton::Left, Modifiers::none());
            }
            cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            assert!(view.read_with(cx, |viewer, _| viewer.controls.form_notice.is_none()));
        }
        cx.simulate_click(start, Modifiers::none());
        assert!(view.read_with(cx, |viewer, _| viewer.controls.form_notice.is_some()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn switching_tools_retires_only_that_panes_form_offer_and_its_action(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::editor::Tool;
        let dir = tempfile::tempdir().unwrap();
        let (_, mut cx, (_, tab, view), (_, other_tab, other)) =
            crate::workspace::session::tests::two_pane_pdf_split(dir.path(), cx);
        for pane in [&view, &other] {
            pane.update(&mut cx, |viewer, cx| viewer.tell_form(cx));
        }
        let notice = |view: &Entity<Viewer>, tab: &str, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .collect_toasts(tab, view, cx)
                    .into_iter()
                    .find(|item| item.id.starts_with("viewer-form-"))
            })
        };
        let action = notice(&view, &tab, &mut cx).unwrap().actions[0]
            .on_click
            .clone();
        view.update(&mut cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
        cx.run_until_parked();
        assert!(notice(&view, &tab, &mut cx).is_none());
        assert!(notice(&other, &other_tab, &mut cx).is_some());
        cx.update(|window, cx| action(window, cx));
        view.update(&mut cx, |viewer, cx| {
            assert_eq!(viewer.editor.tool, Some(Tool::Draw));
            viewer.arm(Tool::Draw, cx);
            viewer.tell_form(cx);
        });
        assert!(notice(&view, &tab, &mut cx).is_none());
    }

    #[gpui::test]
    fn a_click_on_a_form_field_says_once_that_it_cannot_be_filled_in(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::editor::Tool;
        for hand in [false, true] {
            let (dir, view, cx) = editable_tab("form-field", cx);
            let [on_field, _] = mount(&view, cx, false);
            // A page of `fields`, and whether a click on the first of them is answered.
            let click = |fields: serde_json::Value, cx: &mut VisualTestContext| {
                view.update(cx, |viewer, cx| {
                    let doc = viewer.document.as_mut().unwrap();
                    let place = doc.text.placement(1).unwrap();
                    doc.text = linked_page(fields);
                    doc.text.place(std::iter::once(place));
                    cx.notify();
                });
                cx.run_until_parked();
                cx.simulate_click(on_field, Modifiers::none());
                cx.run_until_parked();
                cx.read(|cx| view.read(cx).controls.form_notice.is_some())
            };
            let field = |kind: &str, more: serde_json::Value| {
                let mut field = json!({"subtype":"Widget","id":"f","rect":[100,680,150,720],
                    "fieldType":kind});
                field
                    .as_object_mut()
                    .unwrap()
                    .extend(more.as_object().unwrap().clone());
                json!([field])
            };
            view.update(cx, |viewer, _| viewer.hand = hand);
            assert!(!click(json!([]), cx), "the empty page");
            for (kind, more) in [
                ("Tx", json!({"readOnly": true})),
                ("Tx", json!({"password": true})),
                ("Btn", json!({"pushButton": true})),
                ("Sig", json!({})),
            ] {
                assert!(!click(field(kind, more), cx), "{kind} is not filled in");
            }
            // With a tool on, the click is the tool's.
            view.update_in(cx, |viewer, _, cx| viewer.arm(Tool::Highlight, cx));
            assert!(!click(field("Tx", json!({})), cx));
            view.update_in(cx, |viewer, _, cx| viewer.arm(Tool::Highlight, cx));

            assert!(click(field("Tx", json!({})), cx), "hand: {hand}");
            let id = view.read_with(cx, |viewer, _| {
                format!("viewer-form-tab-{}", viewer.document.as_ref().unwrap().id)
            });
            let shown = |cx: &mut VisualTestContext| {
                cx.update(|_, cx| {
                    let items = view.read(cx).collect_toasts("tab", &view, cx);
                    items.into_iter().find(|item| item.id == id.as_str())
                })
            };
            let notice = shown(cx).expect("the notice");
            // Its button turns the text box on and puts the notice away.
            let action = notice.actions.first().expect("a button").on_click.clone();
            cx.update(|window, cx| action(window, cx));
            cx.run_until_parked();
            assert!(shown(cx).is_none());
            view.update_in(cx, |viewer, _, cx| {
                assert_eq!(viewer.editor.tool, Some(Tool::Text));
                viewer.arm(Tool::Text, cx);
            });
            // A delayed activation of the dismissed notice cannot arm a tool again.
            cx.update(|window, cx| action(window, cx));
            assert!(view.read_with(cx, |viewer, _| viewer.editor.tool.is_none()));
            assert!(!click(field("Ch", json!({})), cx), "once per document");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn annotation_parity_quick_note_leaves_the_page_and_sidebar_in_place(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{catalog::Command::*, commands::Action::Reader};
        let (dir, view, cx) = editable_tab("quick-note", cx);
        let bounds = |cx: &VisualTestContext| {
            cx.read(|cx| {
                let v = view.read(cx);
                (
                    v.page_hitbox.as_ref().unwrap().bounds,
                    v.sides.sidebar_open(),
                    v.sidebar_panel(),
                )
            })
        };
        let run = |cx: &mut VisualTestContext, action| {
            cx.update(|window, cx| view.update(cx, |v, cx| v.platform(Reader(action), window, cx)));
            cx.run_until_parked();
        };
        for open in [false, true] {
            if open {
                run(cx, ToggleSidebar);
            }
            let before = bounds(cx);
            run(cx, QuickNote);
            assert_eq!(bounds(cx), before);
            cx.update(|window, cx| {
                let focus = view.read(cx).focus_state(window, cx);
                assert!(Reader(QuickNote).state(focus).selected);
                assert!(!Reader(TextSelect).state(focus).selected);
                assert!(!Reader(DragMode).state(focus).selected);
            });
            run(cx, QuickNote);
            assert_eq!(bounds(cx), before);
            cx.update(|window, cx| {
                assert!(
                    Reader(TextSelect)
                        .state(view.read(cx).focus_state(window, cx))
                        .selected
                )
            });
        }
        run(cx, DragMode);
        run(cx, QuickNote);
        let before = bounds(cx);
        cx.simulate_click(before.0.center(), Modifiers::none());
        assert_eq!(bounds(cx), before);
        cx.read(|cx| assert!(view.read(cx).note_draft(cx).unwrap().sticky_note()));
        cx.simulate_keystrokes("escape");
        assert_eq!(bounds(cx), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_parity_cursor_follows_the_armed_tool_instead_of_links(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{catalog::Command::*, commands::Action::*};
        let (dir, view, cx) = editable_tab("tool-cursor", cx);
        for (action, expected) in [
            (Reader(QuickNote), "Crosshair"),
            (TextBox, "IBeam"),
            (Rectangle, "Crosshair"),
            (Draw, "Crosshair"),
            (Highlight, "IBeam"),
            (Reader(TextSelect), "PointingHand"),
        ] {
            cx.update(|window, cx| view.update(cx, |v, cx| v.platform(action, window, cx)));
            cx.run_until_parked();
            let [start, _] = mount(&view, cx, true);
            cx.run_until_parked();
            cx.simulate_mouse_move(start, None, Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| {
                assert_eq!(
                    cx.debug_state()["windows"][0]["cursor_style"],
                    expected,
                    "{action:?}"
                )
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_parity_markup_arms_before_a_selection_and_writes_on_release(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::commands::Action::*;
        let (dir, view, cx) = editable_tab("arm-markup", cx);
        for (action, subtype) in [
            (Highlight, "Highlight"),
            (Underline, "Underline"),
            (StrikeOut, "StrikeOut"),
            (Squiggly, "Squiggly"),
        ] {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.platform(action, window, cx);
                    assert!(
                        action.state(v.focus_state(window, cx)).selected,
                        "{action:?}"
                    );
                })
            });
            cx.run_until_parked();
            let [start, end] = mount(&view, cx, true);
            cx.run_until_parked();
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    let (_, edits) = v.edit_snapshot().unwrap();
                    assert_eq!(edits.live().next().unwrap().fields["subtype"], subtype);
                    assert!(!action.state(v.focus_state(window, cx)).selected);
                    assert_eq!(v.page, 1);
                    v.history(false, cx);
                    assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 0);
                })
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_parity_agent_picking_a_tool_does_not_edit_a_prior_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("agent-tool", cx);
        let [start, end] = mount(&view, cx, false);
        cx.run_until_parked();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(v.document.as_ref().unwrap().text.has_selection());
                for tool in [
                    "note",
                    "highlight",
                    "underline",
                    "strikethrough",
                    "squiggly",
                    "draw",
                    "select",
                ] {
                    let input = json!({"tool":tool});
                    let answer = v
                        .agent_action(
                            "annotation.select_tool",
                            input.as_object().unwrap(),
                            false,
                            window,
                            cx,
                        )
                        .unwrap();
                    let crate::viewport::agent::Run::Done(value) = answer else {
                        panic!("unexpected job")
                    };
                    assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 0, "{tool}");
                    assert_eq!(
                        value["annotationTool"],
                        if tool == "select" { "none" } else { tool }
                    );
                }
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_assistant_shape_that_no_save_can_write_is_refused(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-shape", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let mut create = |v: &mut Viewer, input: serde_json::Value| {
                    let id = "annotation.create_shape";
                    v.agent_action(id, input.as_object().unwrap(), false, window, cx)
                };
                // Points instead of fractions of the page: both corners end at the page corner.
                let points =
                    json!({"shape": "rectangle", "x": 100, "y": 200, "width": 50, "height": 20});
                assert!(create(v, points).is_err());
                assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 0);

                let strong = json!({"shape": "rectangle", "x": 0.1, "y": 0.2, "width": 0.3,
                    "height": 0.2, "opacity": 50, "strokeWidth": -1});
                assert!(create(v, strong).is_ok());
                let edits = v.edit_snapshot().unwrap().1;
                let shape = edits.live().next().unwrap();
                assert_eq!(shape.fields["opacity"], 1.0);
                assert!(shape.fields["strokeWidth"].as_f64().unwrap() > 0.);
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_parity_annotations_command_opens_and_checks_the_actual_sidebar_tab(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::commands::Action::Edit;
        let (dir, view, cx) = editable_tab("show-annotations", cx);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.platform(Edit, window, cx);
                assert!(v.annotations_panel_open());
                assert!(Edit.state(v.focus_state(window, cx)).selected);
                v.toggle_sidebar(window, cx);
                assert!(!Edit.state(v.focus_state(window, cx)).selected);
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_text_is_selected_and_copied_while_a_note_stays_open(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("text-beside-note", cx);
        let [start, end] = mount(&view, cx, false);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.editor.tool = Some(crate::viewport::editor::Tool::Note);
                // Away from the text, near the lower right corner of the page.
                let area = viewer.page_hitbox.as_ref().unwrap().bounds;
                let at = area.bottom_right() - point(px(60.), px(60.));
                assert!(viewer.note_pointer(at, false, window, cx));
                viewer.editor.tool = None;
            })
        });
        cx.run_until_parked();
        cx.simulate_input("Draft");
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        // The keys of the page must not reach the open note.
        cx.simulate_keystrokes("delete");
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.document.as_ref().unwrap().text.has_selection());
                assert!(viewer.focus.is_focused(window));
                assert_eq!(viewer.editor.note_draft(cx).unwrap().text, "Draft");
                viewer.platform(crate::shell::commands::Action::Copy, window, cx);
                assert_eq!(viewer.editor.note_draft(cx).unwrap().text, "Draft");
            })
        });
        // Escape on the page cannot take focus back into a card.
        cx.simulate_keystrokes("escape");
        cx.simulate_input("ed");
        cx.read(|cx| {
            assert_eq!(view.read(cx).editor.note_draft(cx).unwrap().text, "Draft");
        });
        let _ = std::fs::remove_dir_all(dir);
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
                assert_eq!(
                    viewer.editor.tool,
                    Some(crate::viewport::editor::Tool::Note)
                );
                assert!(!viewer.editor.composing());
                viewer.platform(Action::Reader(Command::QuickNote), window, cx);
                viewer.run_canvas_choice(
                    crate::viewport::context_menu::CanvasChoice::AddNoteToSelection {
                        generation: viewer.shown_generation(),
                    },
                    window,
                    cx,
                );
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
    fn the_menu_on_a_highlight_inside_selected_text_copies_the_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::commands::Action;
        use crate::viewport::context_menu::CanvasChoice;
        use crate::viewport::controls::Choice;
        let (dir, view, cx) = editable_tab("selection-over-highlight", cx);
        let [start, end] = mount(&view, cx, false);
        cx.run_until_parked();
        let drag = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        };
        drag(cx);
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_canvas_choice(CanvasChoice::MarkupSelection(Action::Highlight), window, cx);
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 1);
        });
        cx.run_until_parked();
        drag(cx);
        view.update_in(cx, |viewer, window, cx| {
            // A drag that begins beside the highlight leaves it unselected.
            viewer.editor.select(None);
            let selected = viewer.selected_text_for_test();
            assert!(!selected.is_empty());
            // The middle of the word: its edge is a matter of rounding.
            let inside = point((start.x + end.x) * 0.5, start.y);
            viewer.canvas_context_menu(inside, window, cx);
            assert_eq!(viewer.editor.selected.len(), 1);
            let copy = viewer
                .controls
                .menu_choice_matching(
                    |choice| matches!(choice, Choice::Canvas(CanvasChoice::CopySelection)),
                    cx,
                )
                .expect("the selection's own Copy");
            viewer.chosen(copy, window, cx);
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(copied, Some(selected));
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

    fn footnote_round_trip(
        cx: &mut gpui::TestAppContext,
        mode: crate::layout::ViewMode,
        dest: usize,
    ) {
        let (dir, view, cx) = editable_tab("footnote", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, gpui::size(px(900.), px(672.)));
        view.update(cx, |v, cx| {
            v.set_view_mode(mode);
            v.set_continuous(true);
            v.zoom_to(super::Zoom::Manual(1.5), v.centre());
            v.jump(1);
            v.scroll.left = 0.;
            cx.notify();
        });
        cx.run_until_parked();
        let notch = |cx: &mut VisualTestContext| {
            view.update(cx, |v, cx| {
                v.hear(
                    &gpui::ScrollEvent {
                        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-24.))),
                        touch_phase: gpui::TouchPhase::Started,
                        ..Default::default()
                    },
                    cx,
                )
            });
            cx.run_until_parked();
        };
        notch(cx);
        let start = cx.update(|_, cx| view.update(cx, |v, cx| {
            let doc = v.document.as_mut().unwrap();
            let place = doc.text.placement(1).unwrap();
            doc.text = linked_page(json!([{"subtype":"Link","id":"footnote","rect":[100,680,150,720],"dest":[dest,{"name":"XYZ"},0,64,null]}]));
            doc.text.place(std::iter::once(place));
            cx.notify();
            let [a, _, _, d, x, y] = place.matrix;
            point(px((a * 110. + x) as f32), px((d * 700. + y) as f32))
        }));
        cx.run_until_parked();
        let position = |cx: &mut VisualTestContext| cx.read(|cx| view.read(cx).scroll);
        let link = position(cx);
        cx.simulate_click(start, Modifiers::none());
        cx.run_until_parked();
        let landing = position(cx);
        assert!(
            landing.top > link.top + 400.,
            "link must move to the footnote"
        );
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(v.page, dest + 1);
            assert_eq!(v.live_anchor().page, dest + 1);
            if dest == 3 {
                let g = v.geometry.as_ref().unwrap();
                assert!((landing.top - (g.physical_scroll_height - g.viewport_height)).abs() < 1.);
            }
        });
        if dest != 3 {
            notch(cx);
            assert!(position(cx).top > landing.top);
        }
        let note = position(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        for (direction, expected) in [
            (gpui::NavigationDirection::Back, link),
            (gpui::NavigationDirection::Forward, note),
        ] {
            cx.simulate_mouse_down(start, MouseButton::Navigate(direction), Modifiers::none());
            cx.run_until_parked();
            let actual = position(cx);
            assert!(
                (actual.top - expected.top).abs() < 1. && (actual.left - expected.left).abs() < 1.,
                "{direction:?}: {actual:?} expected {expected:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoomed_same_page_footnote_after_scrolling(cx: &mut gpui::TestAppContext) {
        footnote_round_trip(cx, crate::layout::ViewMode::Single, 0);
    }

    #[gpui::test]
    fn next_page_footnote_after_scrolling(cx: &mut gpui::TestAppContext) {
        footnote_round_trip(cx, crate::layout::ViewMode::Single, 1);
    }

    #[gpui::test]
    fn last_page_footnote_clamps_and_returns_without_another_scroll(cx: &mut gpui::TestAppContext) {
        footnote_round_trip(cx, crate::layout::ViewMode::Single, 3);
    }

    #[gpui::test]
    fn facing_footnote_after_scrolling(cx: &mut gpui::TestAppContext) {
        footnote_round_trip(cx, crate::layout::ViewMode::Facing, 0);
    }

    #[gpui::test]
    fn link_tab_clicks_keep_the_place_and_side_buttons_step_through_history(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("link-tab", cx);
        let [start, end] = mount(&view, cx, true);
        cx.run_until_parked();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _events = cx.update(|_, cx| {
            let opened = opened.clone();
            cx.subscribe(&view, move |_, event: &super::super::TabEvent, _| {
                if let super::super::TabEvent::OpenView { view, .. } = event {
                    let anchor = view.link_destination();
                    assert_eq!(anchor.page_x_fraction, 0.75);
                    assert_eq!(anchor.page_y_fraction, 0.25);
                    opened.borrow_mut().push(view.page());
                }
            })
        });
        let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::none());
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_mouse_up(start, MouseButton::Middle, Modifiers::none());
        assert!(
            opened.borrow().is_empty(),
            "an abandoned press cannot open a tab"
        );
        cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(start, MouseButton::Middle, Modifiers::none());
        cx.simulate_click(start, secondary);
        // A drag from the link is not a click.
        cx.simulate_mouse_down(start, MouseButton::Left, secondary);
        cx.simulate_mouse_move(end, MouseButton::Left, secondary);
        cx.simulate_mouse_up(end, MouseButton::Left, secondary);
        assert_eq!(*opened.borrow(), [2, 2]);
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);

        // Two small pages fit at once: one at a time gives history a place to leave.
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.set_continuous(false)));
        cx.simulate_click(start, Modifiers::none());
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        for (direction, page) in [
            (gpui::NavigationDirection::Back, 1),
            (gpui::NavigationDirection::Forward, 2),
        ] {
            cx.simulate_mouse_down(start, MouseButton::Navigate(direction), Modifiers::none());
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| view.read(cx).page), page, "{direction:?}");
        }
        assert_eq!(opened.borrow().len(), 2);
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

    #[gpui::test]
    fn middle_button_drag_pans_in_select_and_annotation_modes_without_opening_links(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::editor::Tool;

        let (dir, view, cx) = editable_tab("middle-button-pan", cx);
        let [start, _] = mount(&view, cx, true);
        cx.run_until_parked();

        // Zoom in so both horizontal and vertical axes have scroll headroom.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom_to(super::super::Zoom::Manual(8.0), (0.0, 0.0));
                viewer.scroll_by(40.0, 40.0);
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();

        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _events = cx.update(|_, cx| {
            let opened = opened.clone();
            cx.subscribe(&view, move |_, event: &super::super::TabEvent, _| {
                if let super::super::TabEvent::OpenView { view, .. } = event {
                    opened.borrow_mut().push(view.page());
                }
            })
        });

        let before = cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.hand, "starts in Select mode, not Hand mode");
            viewer.scroll
        });
        let dragged = point(start.x - px(24.), start.y - px(32.));

        // Middle-drag starting on the link (> 8 px) pans both axes and does NOT open a tab.
        cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::none());
        assert!(cx.read(|cx| matches!(
            view.read(cx).drag,
            Some(super::super::Drag::Pan(_, MouseButton::Middle, _))
        )));
        cx.simulate_mouse_move(dragged, MouseButton::Middle, Modifiers::none());
        let after_select_pan = cx.read(|cx| view.read(cx).scroll);
        assert!(
            after_select_pan.left > before.left + 15.0 && after_select_pan.top > before.top + 20.0,
            "middle-drag in Select mode must pan both axes: before={before:?} after={after_select_pan:?}"
        );
        cx.simulate_mouse_up(dragged, MouseButton::Middle, Modifiers::none());
        assert!(cx.read(|cx| view.read(cx).drag.is_none()));
        assert!(cx.read(|cx| !view.read(cx).hand));
        assert!(
            opened.borrow().is_empty(),
            "middle-drag > 8 px on a link must pan instead of opening a new tab"
        );

        // Mouse move after release must not keep scrolling.
        cx.simulate_mouse_move(
            point(dragged.x - px(30.), dragged.y - px(30.)),
            None,
            Modifiers::none(),
        );
        assert_eq!(cx.read(|cx| view.read(cx).scroll), after_select_pan);

        // Middle-drag also pans while an annotation tool (Draw) is armed with a mouse,
        // without drawing a stroke or disarming the tool.
        view.update(cx, |viewer, cx| {
            viewer.editor.tool = Some(Tool::Draw);
            cx.notify();
        });
        cx.run_until_parked();
        let before_draw_pan = cx.read(|cx| view.read(cx).scroll);
        let draw_drag = point(start.x + px(15.), start.y + px(20.));
        cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_move(draw_drag, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(draw_drag, MouseButton::Middle, Modifiers::none());
        let after_draw_pan = cx.read(|cx| view.read(cx).scroll);
        assert!(
            after_draw_pan.top < before_draw_pan.top - 10.0,
            "middle-drag while Draw is armed must pan: before={before_draw_pan:?} after={after_draw_pan:?}"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.tool, Some(Tool::Draw));
            assert!(viewer.editor.stroke.is_none());
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use crate::selection::tests::linked_page;

    #[gpui::test]
    fn links_with_xyz_zoom_or_fit_r_keep_reader_zoom_and_land_at_place(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::layer::Destination;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.zoom = Zoom::Manual(2.);
            let bounds = gpui::Bounds::new(point(px(0.), px(0.)), gpui::size(px(700.), px(400.)));
            viewer.prepare(bounds, 1., false, cx);
            let text = linked_page(json!([
                {"subtype":"Link","id":"zoom","rect":[100,680,150,720],
                 "dest":[1,{"name":"XYZ"},120,600,2.5]}
            ]));
            viewer.document.as_mut().unwrap().text = text;
            let hit = viewer.point_hit(point(px(120.), px(92.))).unwrap();
            viewer.activate_link(hit.link.unwrap(), "pointer", cx);
            assert_eq!((viewer.page, viewer.zoom), (2, Zoom::Manual(2.)));
            let [x, y] = viewer.reading_point(2, false).unwrap();
            assert!(
                (x - 120.).abs() < 0.01 && (y - 600.).abs() < 0.01,
                "{x}, {y}"
            );

            let fit_r =
                Destination::bookmark(&json!({"kind":"FitR","coordinates":[100,400,200,600]}));
            viewer.activate_link(LinkTarget::Page(3, fit_r), "keyboard", cx);
            assert_eq!((viewer.page, viewer.zoom), (3, Zoom::Manual(2.)));
            let [_, top] = viewer.reading_point(3, false).unwrap();
            assert!((top - 600.).abs() < 0.01, "{top}");
        });
    }

    #[gpui::test]
    fn xyz_keeps_null_axes_and_back_replays_columns(cx: &mut gpui::TestAppContext) {
        use crate::workspace::navigation::Step;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.view_mode = layout::ViewMode::Facing;
            viewer.zoom = Zoom::Manual(5.);
            let bounds = gpui::Bounds::new(point(px(0.), px(0.)), gpui::size(px(700.), px(400.)));
            let go = |viewer: &mut Viewer, page, coords, cx: &mut Context<Viewer>| {
                let item = json!({"kind":"XYZ","coordinates":coords});
                let dest = crate::selection::layer::Destination::bookmark(&item);
                viewer.activate_link(LinkTarget::Page(page, dest), "keyboard", cx);
                viewer.prepare(bounds, 1., false, cx);
            };
            let check = |v: &Viewer, page: usize, x: f64, y: f64| {
                assert_eq!(v.page, page);
                let rect = v.geometry.as_ref().unwrap().page_rects[page - 1];
                assert!((v.scroll.left - rect.left - x * 5.).abs() < 0.01);
                assert!((v.scroll.top - rect.top - (792. - y) * 5.).abs() < 0.01);
            };
            for continuous in [true, false] {
                viewer.continuous = continuous;
                viewer.prepare(bounds, 1., false, cx);
                viewer.jump(1);
                go(viewer, 1, json!([40, 700, null]), cx);
                go(viewer, 1, json!([230, null, null]), cx);
                check(viewer, 1, 230., 700.);
                go(viewer, 2, json!([null, 520, null]), cx);
                check(viewer, 2, 230., 520.);
                viewer.navigate(Step::Back, cx);
                check(viewer, 1, 230., 700.);
                viewer.navigate(Step::Back, cx);
                check(viewer, 1, 40., 700.);
                viewer.navigate(Step::Forward, cx);
                check(viewer, 1, 230., 700.);
                viewer.navigate(Step::Forward, cx);
                check(viewer, 2, 230., 520.);
            }
            // The left leaf owns the top edge, but the right leaf is selected.
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[1].view_box = [0., 0., 390., 480.];
            doc.pages[3] = doc.pages[1];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(1.);
            viewer.jump(2);
            viewer.scroll_by(-220., 260.);
            let before = viewer.scroll;
            go(viewer, 2, json!([null, 220, null]), cx);
            assert_eq!(viewer.scroll.left, before.left);
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 2);
            assert!((viewer.scroll.top - before.top).abs() < 0.01);
            assert!((viewer.scroll.left - before.left).abs() < 0.01);
            go(viewer, 4, json!([null, 220, null]), cx);
            assert_eq!(viewer.page, 4);
            assert!((viewer.scroll.left - before.left).abs() < 0.01);

            // Exchange the right leaves. Back must follow the reading edge on
            // page one, even though the indicated leaf now belongs to row two.
            let doc = viewer.document.as_mut().unwrap();
            doc.pages.swap(1, 3);
            doc.pages_generation += 1;
            let map = crate::history::pages::PageMap::reorder(&[0, 3, 2, 1]).unwrap();
            viewer.tab.history.follow(&map);
            viewer.jump(2);
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 1);
            assert!((viewer.scroll.top - before.top).abs() < 0.01);
            assert!((viewer.scroll.left - before.left).abs() < 0.01);
            viewer.jump(2);
            viewer.zoom_to(Zoom::FitHeight, viewer.centre());
            viewer.scroll_by(0., 75.);
            let top = viewer.scroll.top;
            go(viewer, 2, json!([50, null, null]), cx);
            assert_eq!(viewer.scroll.top, top);

            // Start above the short leaf in a middle spread so neither end of
            // the document constrains the inherited vertical offset.
            viewer.zoom = Zoom::Manual(1.);
            for (rotation, coords) in [(0, json!([50, null, null])), (90, json!([null, 50, null]))]
            {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages[3].rotation = rotation;
                let spread = [doc.pages[2], doc.pages[3]];
                doc.pages.truncate(4);
                doc.pages.extend(spread);
                doc.pages_generation += 1;
                viewer.jump(4);
                viewer.scroll_by(0., -35.);
                let offset =
                    viewer.scroll.top - viewer.geometry.as_ref().unwrap().page_rects[3].top;
                assert!(offset < -30.);
                go(viewer, 6, coords, cx);
                assert_eq!(viewer.page, 6);
                let top = viewer.geometry.as_ref().unwrap().page_rects[5].top;
                assert!((viewer.scroll.top - top - offset).abs() < 0.01);
            }
        });
    }

    #[gpui::test]
    fn a_named_link_lands_at_the_pdf_coordinate_during_a_coast(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut text = linked_page(json!([
                {"subtype":"Link","id":"name","rect":[100,680,150,720],"dest":"anchor"}
            ]));
            text.request(2, 1);
            text.receive(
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
            // Fingers begin every coast.
            let begin = ScrollEvent {
                touch_phase: gpui::TouchPhase::Started,
                source: Default::default(),
                ..packet.clone()
            };
            viewer.hear(&begin, cx);
            let hit = viewer.point_hit(point(px(120.), px(92.))).unwrap();
            assert_eq!((hit.page, hit.page_point), (1, [120., 700.]));
            viewer.activate_link(hit.link.unwrap(), "pointer", cx);
            let geometry = viewer.geometry.as_ref().unwrap();
            let rect = geometry.page_rects[2];
            assert!((viewer.scroll.top - (rect.top + rect.height * 0.25)).abs() < 0.01);
            let landing = viewer.scroll;
            viewer.hear(&packet, cx);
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
