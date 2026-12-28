//! A clicked label sizes itself to the field. Dragging chooses the wrap
//! width instead. Size both in the displayed page, then undo the view turn.
use super::{
    Action, Context, Draft, Editor, NoteDraft, PageBox, Pixels, Point, Settings, Viewer, Window,
};
use crate::pilot_edit::geometry::{Rect, label_page, marker_point};
use crate::{
    pilot_edit::{kinds::handles::HANDLES, label_height},
    ui::{self, TooltipExt, tokens},
    viewport::annotations::{Carry, Grip},
};
use gpui::{
    AnyElement, Bounds, CursorStyle, Focusable, MouseButton, MouseDownEvent, Role, div, point,
    prelude::*, px, size, svg,
};
use serde_json::json;

/// The PDF writer pads each side by 0.3 em.
const PADDING: f64 = 0.6;

/// Where a new label is being placed. Once open, its draft knows the box.
#[derive(Clone, Copy)]
pub(super) struct Label {
    number: usize,
    page: PageBox,
    displayed: PageBox,
    rotation: u16,
    size: f64,
    press: Point<Pixels>,
    anchor: [f64; 2],
    end_x: Option<f64>,
}

impl Label {
    pub(super) fn new(
        number: usize,
        page: PageBox,
        pdf: [f64; 2],
        press: Point<Pixels>,
        size: f64,
        view_rotation: u16,
    ) -> Self {
        let rotation = (360 - view_rotation) % 360;
        let displayed = label_page(page, rotation);
        Self {
            number,
            page,
            displayed,
            rotation,
            size,
            press,
            anchor: marker_point(displayed, pdf),
            end_x: None,
        }
    }

    fn em(self) -> [f64; 2] {
        let (_, w, h) =
            crate::layout::page_transform(self.page.view_box, 1., 1., self.displayed.rotation);
        [self.size / w, self.size / h]
    }

    fn initial(self) -> Rect {
        let [x, y] = self.anchor;
        let [em_x, em_y] = self.em();
        let end = self.end_x.unwrap_or(x);
        let width = (end - x).abs().max(2. * em_x).min(1.);
        let height = (label_height(1) * em_y).min(1.);
        let left = if end < x { x - width } else { x };
        Rect {
            left: left.clamp(0., 1. - width),
            top: y.clamp(0., 1. - height),
            width,
            height,
        }
    }

    pub(super) fn layout(self, displayed: Rect) -> Rect {
        displayed.label_in(self.displayed, self.page)
    }

    fn preview(self, displayed: Rect) -> Option<(usize, Rect)> {
        let pdf = displayed.pdf(self.displayed).ok()?;
        Some((self.number, Rect::from_pdf(self.page, pdf).ok()?))
    }
}

/// The width a label's text may take in its upright frame.
fn room(rect: Rect, grows: bool) -> f64 {
    if grows { 1. - rect.left } else { rect.width }
}

/// The box around `lines` lines, the widest of them `widest` em. A growing box starts at the place
/// of `rect` and takes its size from the text alone.
fn fit(mut rect: Rect, grows: bool, [em_x, em_y]: [f64; 2], widest: f64, lines: usize) -> Rect {
    if grows {
        let least = (2. * em_x).min(1.);
        rect.left = rect.left.min(1. - least);
        rect.width = ((widest + PADDING) * em_x).clamp(least, room(rect, true).max(least));
        rect.height = 0.;
    }
    rect.fit_label_height(lines.max(1), em_y)
}

impl Draft {
    fn dragged_label(
        &self,
        carry: &Carry,
        doc: &super::Document,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<(Rect, f64)> {
        carry.label_box(
            doc,
            self.note.annotation(),
            self.field.read(cx).text(),
            self.note.label_field("fontSize")?.as_f64()?,
            window,
        )
    }

    /// The box the open label fills now, for the page and for the PDF.
    pub(super) fn label_rect(
        &self,
        doc: &super::Document,
        window: &mut Window,
        cx: &gpui::App,
    ) -> Option<Rect> {
        let page = *doc.pages.get(self.note.page() - 1)?;
        let rotation = self.note.label_field("rotation");
        let upright = label_page(page, rotation.and_then(|v| v.as_u64()).unwrap_or(0) as u16);
        let placed = self.note.grows();
        let grows = placed.is_some();
        let rect = placed
            .or_else(|| self.note.marker())?
            .label_in(page, upright);
        let size = self.note.label_field("fontSize")?.as_f64()?;
        let (_, w, h) = crate::layout::page_transform(page.view_box, 1., 1., upright.rotation);
        let (widest, lines) = self.field.read(cx).measure_note(
            window,
            room(rect, grows) * w / size - PADDING,
            size as f32 * doc.label_scale(&self.note).unwrap_or(1.),
        );
        Some(fit(rect, grows, [size / w, size / h], widest, lines).label_in(upright, page))
    }
}

impl Editor {
    pub(super) fn label(&self) -> Option<&Draft> {
        self.cards.iter().find(|d| !d.note.sticky_note())
    }
    pub(in crate::viewport) fn label_draft(&self) -> Option<&NoteDraft> {
        self.label().map(|d| &d.note)
    }

    pub(in crate::viewport) fn selected_label(&self) -> Option<&NoteDraft> {
        self.label_draft()
            .filter(|d| self.selected() == Some(d.id()))
    }

    pub(in crate::viewport) fn editing_label(&self) -> Option<&str> {
        self.label_draft().map(NoteDraft::id)
    }
}

impl Viewer {
    pub(in crate::viewport) fn drop_label(
        &mut self,
        carry: &Carry,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let label = self
            .editor
            .cards
            .iter_mut()
            .find(|d| !d.note.sticky_note() && d.note.id() == carry.id);
        let (Some(draft), Some(doc)) = (label, &self.document) else {
            return;
        };
        if let Some((rect, size)) = draft.dragged_label(carry, doc, window, cx) {
            // The user has chosen a box. Further typing wraps inside it.
            draft.note.grow_from(None);
            draft.note.restyle_label("rect", json!(rect));
            if draft.note.label_field("fontSize").and_then(|v| v.as_f64()) != Some(size) {
                draft.note.restyle_label("fontSize", json!(size));
            }
            self.sync_note(cx);
        }
    }

    pub(in crate::viewport) fn restyle_label(
        &mut self,
        key: &str,
        value: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editor_busy(cx)
            && !self.note_waits_for_pages(cx)
            && let Some(draft) = self.editor.cards.iter_mut().find(|d| !d.note.sticky_note())
        {
            draft.note.restyle_label(key, value);
            self.sync_note(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Use the same per-view slice as a drag. Neither the saved glyphs nor
    /// a pending appearance should show through the editable text.
    pub(in crate::viewport) fn hide_edited_label(&mut self) {
        if let Some(id) = self.editor.editing_label()
            && let Some(doc) = &mut self.document
            && doc
                .edits
                .as_ref()
                .is_some_and(|edits| edits.get(id).is_some())
        {
            doc.refresh_slices(Some(&[id.to_owned()]));
        }
    }

    pub(super) fn leave_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.editor.active()
            && !draft.note.sticky_note()
            && !draft.field.read(cx).is_composing()
            && !crate::application::update::sealed(cx)
            && self.accepts_input()
            && !self.is_style_editing(window, cx)
            && !self.controls.menu_open(cx)
        {
            self.finish_note(super::FinishNote::Leave, window, cx);
        }
    }

    pub(super) fn inline_label(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let draft = self
            .editor
            .cards
            .iter_mut()
            .find(|d| !d.note.sticky_note())?;
        let field = &draft.field;
        if draft.blur.is_none() {
            draft.blur = Some(
                cx.on_blur(&field.focus_handle(cx), window, |viewer, window, cx| {
                    // A tab starting its move to another window drops the focus. Nothing took it, and
                    // the move already carries this text.
                    if window.focused(cx).is_some() && !viewer.target_focused_note(window, cx) {
                        viewer.leave_label(window, cx);
                    }
                }),
            );
        }
        let doc = self.document.as_ref()?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let scale = doc.label_scale(&draft.note)?;
        let dragging = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| carry.id == draft.note.id())
            .and_then(|carry| draft.dragged_label(carry, doc, window, cx));
        let font_size = dragging
            .map(|(_, size)| size)
            .or_else(|| draft.note.label_field("fontSize")?.as_f64())?;
        let em = font_size as f32 * scale;
        let rect = if let Some((rect, _)) = dragging {
            rect
        } else {
            draft.label_rect(doc, window, cx)?
        };
        let (bounds, handles) = doc.label_handles(&draft.note, rect)?;
        let offset = bounds.origin - pane.origin;
        let ink = crate::viewport::annotations::color(draft.note.label_field("color"), 1.)
            .unwrap_or_else(|| gpui::rgb(0x111827).into());
        let content = size(
            bounds.size.width - px(0.6 * em),
            bounds.size.height - px(0.3 * em),
        );
        field.update(cx, |f, _| f.set_label_layout(content, em, ink));
        let view = cx.entity();
        let settings = &cx.global::<Settings>().active;
        let palette = crate::ui::contrast::palette(settings.dark);
        let border = gpui::rgba(if self.editor.refused_label == Some(draft.id()) {
            palette.error
        } else {
            palette.toolbar_focus_ring
        });
        let editor = div()
            .on_children_prepainted(move |bounds, _, cx| {
                view.update(cx, |viewer, _| {
                    viewer.edit_buttons.push(("note-field", bounds[0]))
                });
            })
            .id("label-editor")
            .debug_selector(|| "label-editor".into())
            .absolute()
            .left(offset.x)
            .top(offset.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .px(px(0.3 * em))
            .py(px(0.15 * em))
            .flex()
            // A handle can travel back over the field. Let the page's
            // existing drag handler keep receiving those pointer moves.
            .when(dragging.is_none(), |div| div.occlude().cursor_text())
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            });
        #[cfg(target_os = "linux")]
        let editor = {
            let paste_field = field.clone();
            editor.on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                paste_field.update(cx, |field, cx| {
                    field.paste_primary_at(event.position, window, cx);
                });
            })
        };
        #[cfg(not(target_os = "linux"))]
        let editor = editor.on_mouse_down(MouseButton::Middle, |_, _, cx| {
            cx.stop_propagation();
        });
        let editor = editor
            .child(field.clone())
            .child(div().absolute().inset_0().border_1().border_color(border));
        let mut layer = div().absolute().inset_0().child(editor);
        if !self.visual_busy_shown(cx) && bounds.intersects(&pane) {
            let title = settings.strings.text("annotations.moveTextBox").to_owned();
            let border_color: gpui::Hsla = border.into();
            for (index, (handle, center)) in HANDLES.into_iter().zip(handles).enumerate() {
                let delta = center - bounds.center();
                let cursor = ui::handle::resize_cursor(f32::from(delta.x), f32::from(delta.y));
                layer = layer.child(
                    ui::handle::element(
                        ("label-handle", index),
                        center,
                        pane.origin,
                        cursor,
                        border_color,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            viewer.start_label_drag(
                                event.position,
                                Grip::Resize(handle),
                                cursor,
                                rect,
                            );
                            cx.notify();
                        }),
                    ),
                );
            }
            let grip = move_grip(handles[1], handles[5], pane);
            self.edit_buttons.push(("label-move", grip));
            let offset = grip.origin - pane.origin;
            layer = layer.child(
                div()
                    .id("label-move")
                    .debug_selector(|| "label-move".into())
                    .role(Role::Button)
                    .aria_label(title.clone())
                    .app_tooltip(title, "")
                    .absolute()
                    .left(offset.x)
                    .top(offset.y)
                    .w(grip.size.width)
                    .h(grip.size.height)
                    .bg(gpui::rgba(palette.bg))
                    .border_1()
                    .border_color(border)
                    .cursor(CursorStyle::OpenHand)
                    .rounded(px(tokens::RADIUS_XS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            viewer.start_label_drag(
                                event.position,
                                Grip::Move,
                                CursorStyle::ClosedHand,
                                rect,
                            );
                            cx.notify();
                        }),
                    )
                    .child(
                        svg()
                            .path("ph:arrows-out-cardinal")
                            .size(px(tokens::SPACE_12XL))
                            .text_color(gpui::rgba(palette.text)),
                    ),
            );
        }
        Some(layer.into_any_element())
    }

    pub(in crate::viewport) fn cancel_label(&mut self) -> bool {
        self.editor.placing.take().is_some()
    }

    pub(in crate::viewport) fn label_to(&mut self, position: Point<Pixels>) -> bool {
        let Some(label) = &mut self.editor.placing else {
            return false;
        };
        let delta = position - label.press;
        if (label.end_x.is_some() || f32::from(delta.x).hypot(f32::from(delta.y)) >= 6.)
            && let Some(pdf) = self
                .document
                .as_ref()
                .and_then(|doc| doc.text.pdf_point_on(label.number, position))
        {
            label.end_x = Some(marker_point(label.displayed, pdf)[0].clamp(0., 1.));
        }
        true
    }

    pub(in crate::viewport) fn finish_label(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.label_to(position) {
            return false;
        }
        let label = self.editor.placing.take().unwrap();
        let color = self.tool_style(Action::TextBox, cx).0;
        let rect = label.layout(label.initial());
        let mut note = NoteDraft::label(label.number as u32 - 1, rect, label.size, label.rotation)
            .colored(color);
        note.grow_from(label.end_x.is_none().then_some(rect));
        self.open_draft(Ok(note), window, cx)
    }

    pub(in crate::viewport) fn label_preview(&self) -> Option<(usize, Rect)> {
        let label = self.editor.placing?;
        label.preview(label.initial())
    }
}

/// Try the far edge if the toolbar covers the move grip.
fn move_grip(top: Point<Pixels>, bottom: Point<Pixels>, pane: Bounds<Pixels>) -> Bounds<Pixels> {
    let extent = px(tokens::SPACE_16XL);
    let safe = pane.dilate(-extent * 0.5);
    let axis = top - bottom;
    let gap = axis
        * ((tokens::SPACE_16XL * 0.5 + tokens::SPACE_SM)
            / f32::from(axis.x).hypot(f32::from(axis.y)));
    let mut center = top + gap;
    if !safe.contains(&center) && safe.contains(&(bottom - gap)) {
        center = bottom - gap;
    }
    center = point(
        center.x.max(safe.left()).min(safe.right()),
        center.y.max(safe.top()).min(safe.bottom()),
    );
    Bounds::centered_at(center, size(extent, extent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    fn label() -> Label {
        let page = PageBox {
            view_box: [0., 0., 612., 792.],
            user_unit: 1.,
            rotation: 0,
        };
        Label::new(1, page, [100., 720.], point(px(50.), px(50.)), 22., 0)
    }

    fn sized(label: Label, widest: f64, lines: usize) -> Rect {
        let grows = label.end_x.is_none();
        fit(label.initial(), grows, label.em(), widest, lines)
    }

    #[test]
    fn inline_label_keeps_the_first_line_visible_at_the_painted_size() {
        use crate::viewport::{Zoom, editor::Tool, tab::tests::editable_tab};
        use gpui::{EntityInputHandler, Modifiers, TestAppContext, TestDispatcher};

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::field::test_text_system(),
        );
        let (dir, view, cx) = editable_tab("inline-zoom", &mut app);
        for (zoom, size, lines) in [
            (0.5, 22, 1),
            (1., 22, 1),
            (1.18, 22, 1),
            (1.75, 22, 1),
            (1.18, 28, 1),
            (1.18, 28, 2),
        ] {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.zoom_to(Zoom::Manual(zoom), viewer.centre());
                    viewer.jump(1);
                    viewer.arm(Tool::Text, cx);
                })
            });
            cx.run_until_parked();
            let at = cx.read(|cx| {
                let doc = view.read(cx).document.as_ref().unwrap();
                let page = doc.text.placement(1).unwrap().bounds;
                page.origin + point(page.size.width * 0.2, page.size.height * 0.15)
            });
            cx.simulate_click(at, Modifiers::none());
            cx.simulate_input("Sample inline note");
            if lines == 2 {
                cx.simulate_keystrokes("enter");
                cx.simulate_input("Second line");
            }
            if size != 22 {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.restyle_label("fontSize", serde_json::json!(size), cx);
                    })
                });
            }
            cx.run_until_parked();
            let frame = cx.debug_bounds("label-editor").unwrap();
            for reopened in [false, true] {
                if reopened {
                    // Reopen with the fixed PDF rectangle passed to the writer.
                    cx.update(|window, cx| {
                        view.update(cx, |viewer, cx| {
                            let draft = viewer.editor.active().unwrap();
                            let doc = viewer.document.as_ref().unwrap();
                            let mut note = viewer.editor.note_draft(cx).unwrap();
                            note.set_box_rect(draft.label_rect(doc, window, cx).unwrap());
                            note.grow_from(None);
                            viewer.cancel_note(window, cx);
                            viewer.edit_draft(note, window, cx);
                        })
                    });
                    cx.run_until_parked();
                    assert_eq!(cx.debug_bounds("label-editor").unwrap(), frame);
                }
                cx.update(|window, cx| {
                    let viewer = view.read(cx);
                    let field = viewer.editor.active().unwrap().field.clone();
                    let (_, content) = *viewer
                        .edit_buttons
                        .iter()
                        .find(|(id, _)| *id == "note-field")
                        .unwrap();
                    field.update(cx, |field, cx| {
                        let start = field.bounds_for_range(0..0, content, window, cx).unwrap();
                        let end = field.text().len();
                        let last = field
                            .bounds_for_range(end..end, content, window, cx)
                            .unwrap();
                        assert!(
                            start.top() >= content.top(),
                            "first line scrolled away at {zoom}x, {size} pt"
                        );
                        assert!(
                            (last.top() - start.top() - start.size.height * (lines - 1) as f32)
                                .abs()
                                < px(1.)
                        );
                        assert!(last.right() <= content.right());
                        assert!(last.bottom() <= content.bottom() + px(1.));
                    });
                });
            }
            cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.cancel_note(window, cx)));
            cx.run_until_parked();
        }
        app.quit();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A tab move and a crash checkpoint both carry only the draft.
    #[test]
    fn a_growing_label_keeps_its_width_when_only_its_draft_travels() {
        use crate::viewport::{editor::Tool, tab::tests::editable_tab};
        let mut app = gpui::TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            crate::field::test_text_system(),
        );
        let (dir, view, cx) = editable_tab("label-travels", &mut app);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
        cx.run_until_parked();
        let at = cx.read(|cx| {
            let doc = view.read(cx).document.as_ref().unwrap();
            let page = doc.text.placement(1).unwrap().bounds;
            page.origin + point(page.size.width * 0.2, page.size.height * 0.15)
        });
        cx.simulate_click(at, gpui::Modifiers::none());
        let empty = cx.debug_bounds("label-editor").unwrap();
        cx.simulate_input("One line");
        cx.run_until_parked();
        let frame = cx.debug_bounds("label-editor").unwrap();
        assert!(frame.size.width > empty.size.width);
        assert_eq!(frame.size.height, empty.size.height);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let note = viewer.editor.note_draft(cx).unwrap();
                viewer.cancel_note(window, cx);
                viewer.edit_draft(note, window, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("label-editor").unwrap(), frame);
        cx.simulate_input(" and more");
        cx.run_until_parked();
        let longer = cx.debug_bounds("label-editor").unwrap();
        assert!(longer.size.width > frame.size.width, "it stopped growing");
        assert_eq!(longer.size.height, frame.size.height);
        app.quit();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_text_tool_takes_up_the_box_under_the_click() {
        use crate::history::annotations::Kind;
        use crate::viewport::{editor::Tool, tab::tests::editable_tab};
        let mut app = gpui::TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            crate::field::test_text_system(),
        );
        let (dir, view, cx) = editable_tab("label-on-label", &mut app);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let first = json!({
                    "text": "First",
                    "rect": {"left": 0.15, "top": 0.1, "width": 0.3, "height": 0.1},
                    "rotation": 0,
                    "fontSize": 14.0,
                    "color": "#111827",
                });
                edits.create(Kind::TextBox, 0, first).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.arm(Tool::Text, cx);
            })
        });
        cx.run_until_parked();
        // On the box, then on the free page beside it.
        for (across, new) in [(0.2, false), (0.7, true)] {
            let at = cx.read(|cx| {
                let doc = view.read(cx).document.as_ref().unwrap();
                let page = doc.text.placement(1).unwrap().bounds;
                page.origin + point(page.size.width * across, page.size.height * 0.15)
            });
            cx.simulate_click(at, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.read(|cx| {
                let editor = &view.read(cx).editor;
                assert_eq!(editor.label_draft().is_some(), new, "a new box at {across}");
                assert!(new || !editor.selected.is_empty(), "the box is taken up");
            });
        }
        app.quit();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Lines at the bottom edge push the box up. Saving them must not make that its new place.
    #[test]
    fn a_growing_label_returns_to_its_place_after_a_save_of_more_lines() {
        use crate::viewport::{editor::Tool, tab::tests::editable_tab};
        let mut app = gpui::TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            crate::field::test_text_system(),
        );
        let (dir, view, cx) = editable_tab("label-bottom", &mut app);
        let page = PageBox {
            view_box: [0., 0., 612., 792.],
            user_unit: 1.,
            rotation: 0,
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document.as_mut().unwrap().pages[0] = page;
                let placed = Label::new(1, page, [100., 40.], point(px(0.), px(0.)), 22., 0);
                viewer.editor.placing = Some(placed);
                viewer.arm(Tool::Text, cx);
                viewer.editor.placing = Some(placed);
                assert!(viewer.finish_label(placed.press, window, cx));
                let mut boxes = Vec::new();
                for text in ["One", "One\nTwo\nThree\nFour", "One"] {
                    let draft = viewer.editor.active().unwrap();
                    draft.field.update(cx, |field, cx| {
                        field.sync_text(text, false, None, cx);
                    });
                    let doc = viewer.document.as_ref().unwrap();
                    let rect = draft.label_rect(doc, window, cx).unwrap();
                    boxes.push(rect);
                    let mut saved = draft.note.annotation().clone();
                    saved.fields["rect"] = json!(rect);
                    let draft = viewer.editor.active_mut().unwrap();
                    draft.note.sync_committed(&saved, &Default::default());
                }
                assert!(boxes[1].top < boxes[0].top);
                assert_eq!(boxes[2], boxes[0]);
            })
        });
        app.quit();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn horizontal_label_drag_uses_the_width_in_the_turned_view(cx: &mut gpui::TestAppContext) {
        use crate::selection::layer::Placement;
        use crate::viewport::{editor::Tool, tab::tests::editable_tab};
        let (dir, view, cx) = editable_tab("label-view-rotation", cx);
        for rotation in [90, 270, 0, 180] {
            for page_rotation in [0, 90] {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.rotation = rotation;
                        let page = PageBox {
                            view_box: [-15., 38., 597., 830.],
                            user_unit: 1.,
                            rotation: page_rotation,
                        };
                        let (matrix, w, h) = crate::layout::page_transform(
                            page.view_box,
                            1.,
                            1.,
                            (page_rotation + rotation) % 360,
                        );
                        let doc = viewer.document.as_mut().unwrap();
                        doc.pages[0] = page;
                        doc.text.place(std::iter::once(Placement {
                            number: 1,
                            view: page.view_box,
                            matrix,
                            bounds: gpui::Bounds::new(
                                point(px(0.), px(0.)),
                                gpui::size(px(w as f32), px(h as f32)),
                            ),
                        }));
                        viewer.arm(Tool::Text, cx);
                        assert!(viewer.note_pointer(point(px(200.), px(200.)), false, window, cx));
                        assert!(viewer.finish_label(point(px(380.), px(200.)), window, cx));
                        let draft = viewer.editor.note_draft(cx).unwrap();
                        let width = draft.marker().unwrap().width * page.turned_size(0).0;
                        assert_eq!(
                            draft.annotation().fields["rotation"],
                            (360 - rotation) % 360
                        );
                        assert!(
                            (width - 180.).abs() < 0.01,
                            "view {rotation}, page {page_rotation}, width {width}"
                        );
                        viewer.cancel_note(window, cx);
                    })
                });
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clicks_grow_and_shrink_but_a_drag_holds_the_width() {
        let mut label = label();
        let short = sized(label, 1., 1);
        let long = sized(label, 17., 7);
        assert!(short.width * 612. <= 45. && short.height * 792. < 37.);
        assert!(long.width > short.width && long.height * 792. > 210.);
        assert_eq!(sized(label, 1., 1), short);
        label.end_x = Some(0.5);
        let width = 0.5 - 100. / 612.;
        assert_eq!(sized(label, 1., 1).width, width);
        assert_eq!(sized(label, 8., 7).width, width);
        label.end_x = Some(0.01);
        assert!((label.initial().left - 0.01).abs() < 1e-10);
    }

    #[test]
    fn a_label_stays_in_the_actual_crop_even_on_a_tiny_page() {
        for rotation in [0, 90, 180, 270] {
            let tiny = PageBox {
                view_box: [5., 30., 17., 40.],
                user_unit: 1.,
                rotation,
            };
            let label = Label::new(1, tiny, [16., 31.], point(px(5.), px(5.)), 22., 0);
            assert_eq!(label.initial().pdf(tiny).unwrap(), tiny.view_box);
            let page = PageBox {
                view_box: [-35., -47., 500., 660.],
                user_unit: 2.,
                rotation,
            };
            for point in [[480., -46.], [15., 460.]] {
                let label = Label::new(1, page, point, label.press, 22., 0);
                let [l, b, r, t] = sized(label, 25., 11).pdf(page).unwrap();
                assert!(l >= -35. && r <= 500. && b >= -47. && t <= 660.);
            }
        }
    }
}
