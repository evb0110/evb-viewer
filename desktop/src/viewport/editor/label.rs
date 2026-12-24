//! A clicked label sizes itself to the field. Dragging chooses the wrap
//! width instead. Size both in the displayed page, then undo the view turn.
use super::{
    Action, Context, Draft, Editor, Field, NoteDraft, PageBox, Pixels, Point, Settings, Viewer,
    Window,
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

    fn available(self) -> f64 {
        let rect = self.initial();
        if self.end_x.is_some() {
            rect.width
        } else {
            1. - rect.left
        }
    }

    fn sized(self, widest: f64, lines: usize) -> Rect {
        let mut rect = self.initial();
        let [em_x, em_y] = self.em();
        if self.end_x.is_none() {
            rect.width =
                ((widest + 0.6) * em_x).clamp(rect.width, self.available().max(rect.width));
        }
        rect.fit_label_height(lines, em_y)
    }

    pub(super) fn layout(self, displayed: Rect) -> Rect {
        displayed.label_in(self.displayed, self.page)
    }

    fn preview(self, displayed: Rect) -> Option<(usize, Rect)> {
        let pdf = displayed.pdf(self.displayed).ok()?;
        Some((self.number, Rect::from_pdf(self.page, pdf).ok()?))
    }

    fn fit(self, field: &Field, window: &mut Window, scale: f32) -> Rect {
        // The PDF writer pads each side by 0.3 em.
        let (width, lines) = field.measure_note(
            window,
            self.available() / self.em()[0] - 0.6,
            self.size as f32 * scale,
        );
        self.sized(width, lines)
    }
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

    pub(super) fn new_label_rect(
        &self,
        window: &mut Window,
        scale: f32,
        cx: &gpui::App,
    ) -> Option<Rect> {
        let mut label = self.label?;
        label.size = self.note.label_field("fontSize")?.as_f64()?;
        Some(label.layout(label.fit(self.field.read(cx), window, scale)))
    }
}

impl Editor {
    pub(in crate::viewport) fn label_draft(&self) -> Option<&NoteDraft> {
        let draft = self.draft.as_ref()?;
        (!draft.note.sticky_note()).then_some(&draft.note)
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
        let (Some(draft), Some(doc)) = (&mut self.editor.draft, &self.document) else {
            return;
        };
        if let Some((rect, size)) = draft.dragged_label(carry, doc, window, cx) {
            // The user has chosen a box. Further typing wraps inside it.
            draft.label = None;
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
    ) {
        if !self.editor.busy()
            && !self.note_waits_for_pages(cx)
            && let Some(draft) = &mut self.editor.draft
            && !draft.note.sticky_note()
        {
            draft.note.restyle_label(key, value);
            self.sync_note(cx);
            cx.notify();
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
        if let Some(draft) = &self.editor.draft
            && !draft.note.sticky_note()
            && !draft.field.read(cx).is_composing()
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
        let draft = self.editor.draft.as_mut()?;
        let field = &draft.field;
        if draft.blur.is_none() {
            draft.blur = Some(
                cx.on_blur(&field.focus_handle(cx), window, |viewer, window, cx| {
                    // A tab starting its move to another window drops the focus. Nothing took it, and
                    // the move already carries this text.
                    if window.focused(cx).is_some() {
                        viewer.leave_label(window, cx);
                    }
                }),
            );
        }
        let doc = self.document.as_ref()?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let fields = &draft.note.annotation().fields;
        let scale = doc.label_scale(&draft.note)?;
        let dragging = self
            .editor
            .carry
            .as_ref()
            .and_then(|carry| draft.dragged_label(carry, doc, window, cx));
        let font_size = dragging
            .map(|(_, size)| size)
            .or_else(|| draft.note.label_field("fontSize")?.as_f64())?;
        let em = font_size as f32 * scale;
        let rect = if let Some((rect, _)) = dragging {
            rect
        } else if let Some(rect) = draft.new_label_rect(window, scale, cx) {
            rect
        } else {
            // The reopened box retains its width. Preview growth in its
            // reading direction without changing the linked edit's base.
            let page = *doc.pages.get(draft.note.page() - 1)?;
            let rotation = fields.get("rotation").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
            let upright = label_page(page, rotation);
            let rect = draft.note.marker()?.label_in(page, upright);
            let (_, w, h) = crate::layout::page_transform(page.view_box, 1., 1., upright.rotation);
            let (_, lines) =
                field
                    .read(cx)
                    .measure_note(window, rect.width * w / font_size - 0.6, em);
            rect.fit_label_height(lines, font_size / h)
                .label_in(upright, page)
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
        let palette = if settings.dark {
            &tokens::DARK
        } else {
            &tokens::LIGHT
        };
        let border = gpui::rgba(palette.toolbar_focus_ring);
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
        let note = NoteDraft::label(
            label.number as u32 - 1,
            label.layout(label.initial()),
            label.size,
            label.rotation,
        )
        .colored(color);
        self.open_draft(Ok(note), Some(label), window, cx)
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
                            let draft = viewer.editor.draft.as_ref().unwrap();
                            let doc = viewer.document.as_ref().unwrap();
                            let mut note = viewer.editor.note_draft(cx).unwrap();
                            let scale = doc.label_scale(&note).unwrap();
                            note.set_box_rect(draft.new_label_rect(window, scale, cx).unwrap());
                            viewer.cancel_note(window, cx);
                            viewer.edit_draft(note, window, cx);
                        })
                    });
                    cx.run_until_parked();
                    assert_eq!(cx.debug_bounds("label-editor").unwrap(), frame);
                }
                cx.update(|window, cx| {
                    let viewer = view.read(cx);
                    let field = viewer.editor.draft.as_ref().unwrap().field.clone();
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
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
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
        let short = label.sized(1., 1);
        let long = label.sized(17., 7);
        assert!(short.width * 612. <= 45. && short.height * 792. < 37.);
        assert!(long.width > short.width && long.height * 792. > 210.);
        assert_eq!(label.sized(1., 1), short);
        label.end_x = Some(0.5);
        let width = 0.5 - 100. / 612.;
        assert_eq!(label.sized(1., 1).width, width);
        assert_eq!(label.sized(8., 7).width, width);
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
                let [l, b, r, t] = label.sized(25., 11).pdf(page).unwrap();
                assert!(l >= -35. && r <= 500. && b >= -47. && t <= 660.);
            }
        }
    }
}
