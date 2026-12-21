//! A clicked label sizes itself to the field. Dragging chooses the wrap
//! width instead. Size both in the displayed page, then undo the view turn.
use super::{Action, Context, Field, NoteDraft, PageBox, Pixels, Point, Viewer, Window};
use crate::pilot_edit::geometry::{Rect, label_page, marker_point};
use crate::pilot_edit::label_height;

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
        rect.height = (label_height(lines) * em_y).clamp(rect.height, 1.);
        rect.top = rect.top.min(1. - rect.height);
        rect
    }

    pub(super) fn layout(self, displayed: Rect) -> Rect {
        displayed.label_in(self.displayed, self.page)
    }

    fn preview(self, displayed: Rect) -> Option<(usize, Rect)> {
        let pdf = displayed.pdf(self.displayed).ok()?;
        Some((self.number, Rect::from_pdf(self.page, pdf).ok()?))
    }

    pub(super) fn fit(self, field: &Field, window: &mut Window) -> Rect {
        // The PDF writer pads each side by 0.3 em.
        let (width, lines) = field.measure_note(window, self.available() / self.em()[0] - 0.6);
        self.sized(width, lines)
    }
}

impl Viewer {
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

    pub(in crate::viewport) fn label_preview(
        &self,
        window: &mut Window,
        cx: &gpui::App,
    ) -> Option<(usize, Rect)> {
        if let Some(label) = self.editor.placing {
            return label.preview(label.initial());
        }
        let draft = self.editor.draft.as_ref()?;
        let label = draft.label?;
        label.preview(label.fit(draft.field.read(cx), window))
    }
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
                        assert!(viewer.note_pointer(point(px(200.), px(200.)), window, cx));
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
