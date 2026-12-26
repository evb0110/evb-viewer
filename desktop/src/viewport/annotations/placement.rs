//! Pending image controls follow the page's current placement. Measure the
//! localized actions before choosing a side (resolveImagePlacementControlsPosition).
use super::{Frame, Placed, Viewer, distance, frame_corners, stroke_path};
use crate::shell::{
    settings::Settings,
    theme::{KeyboardControl, Theme},
};
use crate::ui::ControlStates as _;
use gpui::{
    AvailableSpace, Bounds, ClickEvent, Context, CursorStyle, FontWeight, MouseButton, Pixels,
    Point, Role, Size, canvas, div, point, prelude::*, px, size,
};

// PdfImagePlacementOverlay places the rotation handle 2.4 rem from the frame
// with 0.6 rem of clearance around the actions; catching size comes from `ui::handle`.
const GRIP_DISTANCE: f32 = 38.4;
const GAP: f32 = 9.6;

pub(super) fn enclosing(points: [Point<Pixels>; 4]) -> Bounds<Pixels> {
    let [a, b, c, d] = points;
    [b, c, d]
        .into_iter()
        .fold(Bounds::new(a, Size::default()), |bounds, p| {
            bounds.union(&Bounds::new(p, Size::default()))
        })
}

pub(super) fn rotate_handle(placed: &Placed, frame: Frame) -> Bounds<Pixels> {
    let center = placed.window(frame.at([0., 0.]));
    let top = placed.window(frame.at([0., -1.]));
    let offset = (top - center) * (GRIP_DISTANCE / distance(top, center));
    crate::ui::handle::catch_bounds(top + offset)
}

struct Controls {
    grip: Bounds<Pixels>,
    top: Point<Pixels>,
    frame: Bounds<Pixels>,
    occupied: Bounds<Pixels>,
}

impl Controls {
    fn for_view(viewer: &Viewer) -> Option<Self> {
        let draft = viewer.editor.image.as_ref()?;
        let placed = Placed::of(viewer.document.as_ref()?, draft)?;
        let mut frame = Frame::of(draft, placed.page)?;
        if let Some(carry) = viewer
            .editor
            .carry
            .as_ref()
            .filter(|carry| carry.press.is_none())
            && let Some(mut patch) = carry.patch(draft, placed.page)
        {
            frame.rect = serde_json::from_value(patch.remove("rect")?).ok()?;
            if let Some(angle) = patch.get("rotation") {
                frame.rotation = angle.as_f64()?;
            }
        }
        let grip = rotate_handle(&placed, frame);
        let top = placed.window(frame.at([0., -1.]));
        let preview = enclosing(frame_corners(&placed, frame));
        let frame = enclosing(placed.corners(frame.rect));
        Some(Self {
            grip,
            top,
            frame,
            occupied: preview.union(&frame).union(&grip),
        })
    }

    fn actions(&self, pane: Bounds<Pixels>, bar: Size<Pixels>) -> Point<Pixels> {
        let inset = pane.dilate(-px(GAP));
        let below = self.occupied.bottom() + px(GAP);
        let above = self.occupied.top() - px(GAP) - bar.height;
        let last = inset.bottom() - bar.height;
        let top = if below > last && above >= inset.top() {
            above
        } else {
            below
        };
        point(
            self.frame
                .left()
                .min(inset.right() - bar.width)
                .max(inset.left()),
            top.min(last).max(inset.top()),
        )
    }
}

impl Viewer {
    pub(in crate::viewport) fn image_controls(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        self.editor.image.as_ref()?;
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let view = cx.entity();
        let buttons = view.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .rounded_full()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .p_1()
            .gap_2()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .occlude()
            .on_children_prepainted(move |bounds, _, cx| {
                buttons.update(cx, |viewer, _| {
                    viewer
                        .edit_buttons
                        .extend(["image-cancel", "image-apply"].into_iter().zip(bounds));
                });
            })
            .children(
                [
                    ("image-cancel", "annotations.cancelImagePlacement", false),
                    ("image-apply", "annotations.embedImageToPage", true),
                ]
                .map(|(id, key, apply)| {
                    let label = strings.text(key).to_owned();
                    div()
                        .id(id)
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .keyboard_control(theme)
                        .cursor_default()
                        .rounded_full()
                        .border_1()
                        .border_color(if apply { theme.primary } else { theme.border })
                        .bg(if apply {
                            theme.raised.on
                        } else {
                            theme.elevated
                        })
                        .text_color(theme.strong)
                        .control_states(theme.raised, false)
                        .py_1()
                        .px_3()
                        .child(label)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.finish_image(apply, cx);
                            window.focus(&viewer.focus, cx);
                        }))
                }),
            );
        let mut grip = div()
            .id("image-rotate")
            .group("ui-handle-rotate")
            .role(Role::Button)
            .aria_label(strings.text("annotations.rotateImage").to_owned())
            .keyboard_control(theme)
            .cursor(CursorStyle::OpenHand)
            .size(px(crate::ui::handle::CATCH))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .child(crate::ui::handle::rotate_visual(theme.primary))
            .on_click(cx.listener(|viewer, event: &ClickEvent, _, cx| {
                // A pointer drag goes through the page's normal carry gesture.
                if let ClickEvent::Keyboard(_) = event
                    && let Some(draft) = &mut viewer.editor.image
                    && let Some(page) = viewer
                        .document
                        .as_ref()
                        .and_then(|d| d.pages.get(draft.page_index as usize))
                    && let Some(patch) = Frame::of(draft, *page).and_then(|f| f.turned(90.))
                {
                    draft.fields.extend(patch);
                    viewer.sync_picture(cx);
                    cx.notify();
                }
            }))
            .into_any_element();
        Some(
            canvas(
                move |pane, window, cx| {
                    let controls = Controls::for_view(view.read(cx))?;
                    if !controls.occupied.intersects(&pane) {
                        return None;
                    }
                    let mut bar = actions
                        .max_w(pane.size.width - px(2. * GAP))
                        .into_any_element();
                    let max = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
                    let measured = bar.layout_as_root(max, window, cx);
                    bar.prepaint_at(controls.actions(pane, measured), window, cx);
                    grip.prepaint_as_root(controls.grip.origin, max, window, cx);
                    view.update(cx, |viewer, _| {
                        viewer.edit_buttons.push(("image-rotate", controls.grip))
                    });
                    Some((controls, grip, bar))
                },
                move |_, layout, window, cx| {
                    if let Some((controls, mut grip, mut bar)) = layout {
                        stroke_path(
                            window,
                            &[controls.top, controls.grip.center()],
                            1.5,
                            false,
                            theme.primary,
                        );
                        grip.paint(window, cx);
                        bar.paint(window, cx);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}
