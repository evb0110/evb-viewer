//! A note window belongs to its draft. Its position is a fraction of the anchor page, so a
//! zoom, sidebar toggle or scroll carries the window without moving the annotation itself.
use super::{Draft, Settings, Theme, Viewer};
use crate::shell::theme::KeyboardControl;
use crate::viewport::comments::{display_timestamp_ms, time_label};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, SharedString, Size, Window, container_query,
    div, point, prelude::*, px, size,
};

#[derive(Default)]
pub(super) struct Position {
    anchor: Option<Point<f32>>,
    grab: Option<Point<Pixels>>,
}

#[derive(Clone, Copy)]
struct Frame {
    page: Bounds<Pixels>,
    pane: Bounds<Pixels>,
    size: Size<Pixels>,
}

impl Frame {
    fn clamp(self, origin: Point<Pixels>) -> Point<Pixels> {
        let margin = point(px(8.), px(8.));
        let min = self.pane.origin + margin;
        let max = self.pane.bottom_right() - margin - point(self.size.width, self.size.height);
        point(
            origin.x.max(min.x).min(max.x).round(),
            origin.y.max(min.y).min(max.y).round(),
        )
    }

    fn anchor(self, origin: Point<Pixels>) -> Point<f32> {
        let offset = origin - self.page.origin;
        point(
            offset.x / self.page.size.width,
            offset.y / self.page.size.height,
        )
    }

    fn resolve(self, anchor: Point<f32>) -> Point<Pixels> {
        self.clamp(
            self.page.origin
                + point(
                    self.page.size.width * anchor.x,
                    self.page.size.height * anchor.y,
                ),
        )
    }
}

impl Viewer {
    /// Layout after the page canvas prepaints, with this very frame's placement.
    pub(in crate::viewport) fn note_window(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let sticky = self.editor.draft.as_ref()?.note.sticky_note();
        let view = cx.entity();
        Some(
            container_query(move |_, window, cx| {
                view.update(cx, |viewer, cx| {
                    if sticky {
                        viewer.floating_note(cx)
                    } else {
                        viewer.inline_label(window, cx)
                    }
                    .unwrap_or_else(|| div().into_any_element())
                })
            })
            .absolute()
            .inset_0(),
        )
    }

    fn floating_note(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note_notice_key = match self.editor.feedback_state().0 {
            Some(key @ ("noteWindow.writeNote" | "noteWindow.saving")) => Some(key),
            _ => None,
        };
        let draft = self.editor.draft.as_mut()?;
        let doc = self.document.as_ref()?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let page = doc.text.placement(draft.note.page())?.bounds;
        if !page.intersects(&pane) {
            return None;
        }
        let frame = Frame {
            page,
            pane,
            size: size(
                (pane.size.width - px(16.)).min(px(380.)),
                (pane.size.height - px(16.)).min(px(260.)),
            ),
        };
        let marker = doc.note_anchor(&draft.note)? + point(px(8.), px(0.));
        let anchor = *draft
            .window
            .anchor
            .get_or_insert_with(|| frame.anchor(frame.clamp(marker)));
        let origin = frame.resolve(anchor);
        let offset = origin - pane.origin;
        let moving = draft.window.grab.is_some();
        draft.field.update(cx, |field, _| {
            field.set_note_width(frame.size.width - px(18.))
        });
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let title = format!(
            "{} · {} {}",
            active.strings.text("annotations.stickyNoteLabel"),
            active.strings.text("annotations.page"),
            draft.note.page()
        );
        let annotation = draft.note.annotation();
        let author = annotation
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| active.strings.text("noteWindow.unknownAuthor"));
        let date = time_label(display_timestamp_ms(annotation), &active.strings)
            .unwrap_or_else(|| active.strings.text("noteWindow.noDate").to_owned());
        let details = format!("{author} · {date}");
        let view = cx.entity();
        let note_notice = note_notice_key.map(|key| active.strings.text(key).to_owned());
        let note = div()
            .on_children_prepainted(move |bounds, _, cx| {
                view.update(cx, |viewer, _| {
                    viewer
                        .edit_buttons
                        .extend(["note-title", "note-field"].into_iter().zip(bounds));
                });
            })
            .id("note-window")
            .role(Role::Group)
            .aria_label(format!("{title} · {details}"))
            .absolute()
            .left(offset.x)
            .top(offset.y)
            .w(frame.size.width)
            .h(frame.size.height)
            .flex()
            .flex_col()
            .gap_2()
            .p(px(8.))
            .rounded_lg()
            .shadow_lg()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .when(!moving, |s| s.occlude())
            .child(
                div()
                    .id("note-title")
                    .text_sm()
                    .text_color(theme.strong)
                    .cursor(CursorStyle::OpenHand)
                    .flex()
                    .flex_col()
                    .child(div().truncate().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted)
                            .truncate()
                            .child(details),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            if let Some(draft) = &mut viewer.editor.draft {
                                draft.window.grab = Some(event.position - origin);
                                cx.notify();
                            }
                        }),
                    ),
            )
            .child(draft.field.clone())
            .child(Self::note_actions(draft, cx))
            .when_some(note_notice, |el, message| {
                el.child(
                    div()
                        .id("note-window-status")
                        .role(Role::Status)
                        .text_xs()
                        .text_color(theme.muted)
                        .truncate()
                        .child(message),
                )
            });
        Some(
            div()
                .size_full()
                .relative()
                .when(moving, |s| s.occlude().cursor(CursorStyle::ClosedHand))
                .on_mouse_move(cx.listener(move |viewer, event: &MouseMoveEvent, _, cx| {
                    viewer.move_note_window(frame, event.position, event.dragging(), cx);
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.move_note_window(frame, event.position, false, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.move_note_window(frame, event.position, false, cx);
                    }),
                )
                .child(note)
                .into_any_element(),
        )
    }

    fn move_note_window(
        &mut self,
        frame: Frame,
        point: Point<Pixels>,
        held: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = &mut self.editor.draft else {
            return;
        };
        let Some(grab) = draft.window.grab else {
            return;
        };
        draft.window.anchor = Some(frame.anchor(frame.clamp(point - grab)));
        if !held {
            draft.window.grab = None;
        }
        self.rested = false;
        cx.notify();
    }

    pub(super) fn note_actions(draft: &Draft, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let labels = active.strings.clone();
        let theme = Theme::new(active.dark);
        let view = cx.entity();
        let button =
            |key: &'static str,
             action: fn(&mut Viewer, &mut Window, &mut Context<Viewer>),
             cx: &mut Context<Self>| {
                let label = SharedString::from(labels.text(key).to_owned());
                div()
                    .id(key)
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(label.clone())
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.overlay)
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        action(viewer, window, cx)
                    }))
            };
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .on_children_prepainted(move |bounds, _, cx| {
                view.update(cx, |viewer, _| {
                    viewer.edit_buttons.extend(
                        ["note-commit", "note-cancel", "note-delete"]
                            .into_iter()
                            .zip(bounds),
                    );
                });
            })
            .child(button("annotations.createNotes", Self::commit_note, cx))
            .child(button("common.cancel", Self::cancel_note, cx))
            .when(draft.note.markup_comment(), |bar| {
                bar.child(button(
                    "noteWindow.deleteNote",
                    |viewer, window, cx| viewer.finish_note(true, window, cx),
                    cx,
                ))
            })
            .into_any_element()
    }
}
