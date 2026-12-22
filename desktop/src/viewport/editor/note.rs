//! A note window belongs to its draft. Its position is a fraction of the anchor page, so a
//! zoom, sidebar toggle or scroll carries the window without moving the annotation itself.
use super::{Draft, Editor, Settings, Theme, Viewer};
use crate::{
    history::annotations::Kind,
    pilot_edit::{AnnotationEdit, NoteDraft, kinds},
    shell::theme::{KeyboardControl, NoteTheme},
    ui::{self, tokens},
    viewport::comments::{display_timestamp_ms, time_label},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, Focusable as _, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Role, SharedString,
    Size, Window, canvas, container_query, div, point, prelude::*, px, size, svg,
};

const NOTE_DEFAULT_WIDTH: f32 = 380.0;
const NOTE_DEFAULT_HEIGHT: f32 = 340.0;
const NOTE_MIN_WIDTH: f32 = 180.0;
const NOTE_MIN_HEIGHT: f32 = 140.0;
const NOTE_HEADER_ACTION_SIZE: f32 = 23.0;
const NOTE_TEXTAREA_FONT_SIZE: f32 = tokens::FONT_SIZE_SM;
const NOTE_TEXTAREA_LINE_HEIGHT: f32 = 1.35 * NOTE_TEXTAREA_FONT_SIZE;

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
            origin.x.min(max.x).max(min.x).round(),
            origin.y.min(max.y).max(min.y).round(),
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

/// Closest point on `rect` to `target`, used to anchor the dashed leader line.
fn closest_point_on_rect(rect: Bounds<Pixels>, target: Point<Pixels>) -> Point<Pixels> {
    point(
        target.x.clamp(rect.left(), rect.right()),
        target.y.clamp(rect.top(), rect.bottom()),
    )
}

fn paint_dashed_connector(
    window: &mut Window,
    start: Point<Pixels>,
    end: Point<Pixels>,
    color: gpui::Hsla,
) {
    let dx = f32::from(end.x - start.x);
    let dy = f32::from(end.y - start.y);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 2.0 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let dash = 6.0_f32;
    let gap = 4.0_f32;
    let mut pos = 0.0_f32;
    while pos < len {
        let seg_end = (pos + dash).min(len);
        let p0 = point(start.x + px(ux * pos), start.y + px(uy * pos));
        let p1 = point(start.x + px(ux * seg_end), start.y + px(uy * seg_end));
        let mut path = PathBuilder::stroke(px(1.5));
        path.add_polygon(&[p0, p1], false);
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
        pos += dash + gap;
    }
}

impl Editor {
    /// The open sticky note draft (`Kind::Note`), exposed to the live inspector.
    pub(in crate::viewport) fn sticky_draft(&self) -> Option<&NoteDraft> {
        let draft = self.draft.as_ref()?;
        (draft.note.annotation().kind == Kind::Note).then_some(&draft.note)
    }
}

impl Viewer {
    /// Recolours the open sticky note draft live (header, pin, and saved entity if existing).
    pub(super) fn recolor_sticky_draft(&mut self, color: &str, cx: &mut Context<Self>) {
        if self.editor.busy() {
            return;
        }
        let Some((id, read_only)) = self.editor.sticky_draft().map(|note| {
            (
                note.id().to_owned(),
                note.annotation().fields.get("readOnly") == Some(&serde_json::Value::Bool(true)),
            )
        }) else {
            return;
        };
        if read_only {
            return;
        }
        let existing = self
            .edit_snapshot()
            .filter(|(_, edits)| edits.get(&id).is_some());
        if let Some((_, mut edits)) = existing {
            match edits.change_selection([(id.as_str(), AnnotationEdit::Color(color))]) {
                Ok(changed) => {
                    if let Some(draft) = &mut self.editor.draft {
                        draft.note.set_color(color);
                    }
                    if changed {
                        self.commit_edits(edits, cx);
                    }
                }
                Err(error) => self.editor.feedback(error.message),
            }
        } else if let Some(draft) = &mut self.editor.draft {
            draft.note.set_color(color);
        }
        self.sync_note(cx);
        cx.notify();
    }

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

    fn delete_open_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy() {
            return;
        }
        let Some(draft) = &self.editor.draft else {
            return;
        };
        if draft.note.markup_comment() {
            self.finish_note(super::FinishNote::DeleteComment, window, cx);
            return;
        }
        let id = draft.note.id().to_owned();
        self.cancel_note(window, cx);
        self.editor.select(Some(id));
        self.delete_annotation(cx);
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
                (pane.size.width - px(16.))
                    .min(px(NOTE_DEFAULT_WIDTH))
                    .max(px(NOTE_MIN_WIDTH).min(pane.size.width - px(8.))),
                (pane.size.height - px(16.))
                    .min(px(NOTE_DEFAULT_HEIGHT))
                    .max(px(NOTE_MIN_HEIGHT).min(pane.size.height - px(8.))),
            ),
        };
        let marker_corners = doc.note_marker_corners(&draft.note);
        let marker = doc.note_anchor(&draft.note)? + point(px(8.), px(0.));
        let anchor = *draft
            .window
            .anchor
            .get_or_insert_with(|| frame.anchor(frame.clamp(marker)));
        let origin = frame.resolve(anchor);
        let offset = origin - pane.origin;
        let moving = draft.window.grab.is_some();

        let existing_note = doc
            .edits
            .as_ref()
            .is_some_and(|edits| edits.get(draft.note.id()).is_some());
        let is_new_sticky = draft.note.annotation().kind == Kind::Note && !existing_note;
        let can_delete_header = existing_note || draft.note.markup_comment();

        let active = &cx.global::<Settings>().active;
        let accent_rgb = kinds::rgb(draft.note.annotation().fields.get("color"));
        let note_theme = Theme::note(active.dark, accent_rgb);
        let title = active
            .strings
            .text("noteWindow.popUpNote")
            .replace("{page}", &draft.note.page().to_string());
        let annotation = draft.note.annotation();
        let author = annotation
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| active.strings.text("noteWindow.unknownAuthor"))
            .to_owned();
        let date = time_label(display_timestamp_ms(annotation), &active.strings)
            .unwrap_or_else(|| active.strings.text("noteWindow.noDate").to_owned());
        let details = format!("{author} · {date}");
        let delete_label = active.strings.text("noteWindow.deleteNote").to_owned();
        let minimize_label = active.strings.text("noteWindow.minimizeNote").to_owned();
        let note_notice = note_notice_key.map(|key| active.strings.text(key).to_owned());

        // Size the bare field to fit cleanly inside the remaining height so header,
        // field, notice, and all action buttons never overflow the card border.
        let field_w = (frame.size.width - px(22.)).max(px(120.));
        let header_est = 54.0_f32;
        let footer_est = if f32::from(frame.size.width) < 300.0 || draft.note.markup_comment() {
            68.0
        } else {
            42.0
        };
        let notice_est = if note_notice.is_some() { 22.0 } else { 0.0 };
        let field_pad = 16.0_f32;
        let raw_field_h =
            (f32::from(frame.size.height) - header_est - footer_est - notice_est - field_pad)
                .max(NOTE_TEXTAREA_LINE_HEIGHT);
        let snapped_lines = (raw_field_h / NOTE_TEXTAREA_LINE_HEIGHT).floor().max(1.0);
        let field_h = snapped_lines * NOTE_TEXTAREA_LINE_HEIGHT;
        draft.field.update(cx, |field, _| {
            field.set_note_width(frame.size.width);
            field.set_label_layout(
                size(field_w, px(field_h)),
                NOTE_TEXTAREA_FONT_SIZE,
                note_theme.text,
            );
        });
        let field_focus = draft.field.focus_handle(cx);

        let view = cx.entity();
        let delete_view = view.clone();
        let minimize_view = view.clone();
        let header_actions = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(can_delete_header, |row| {
                row.child(
                    div().debug_selector(|| "note-header-delete".into()).child(
                        ui::IconButton::new("note-header-delete", "ph:trash", delete_label)
                            .size(px(NOTE_HEADER_ACTION_SIZE))
                            .icon_size(px(tokens::ICON_SIZE_XS))
                            .radius(px(tokens::RADIUS_XS))
                            .icon_color(note_theme.delete_fg)
                            .bg(note_theme.delete_bg)
                            .border_color(note_theme.delete_border)
                            .hover_bg(note_theme.delete_bg)
                            .hover_fg(note_theme.delete_fg)
                            .on_click(move |_, window, cx| {
                                delete_view.update(cx, |viewer, cx| {
                                    viewer.delete_open_note(window, cx);
                                });
                            }),
                    ),
                )
            })
            .child(
                div().debug_selector(|| "note-minimize".into()).child(
                    ui::IconButton::new("note-minimize", "ph:minus", minimize_label)
                        .size(px(NOTE_HEADER_ACTION_SIZE))
                        .icon_size(px(tokens::ICON_SIZE_XS))
                        .radius(px(tokens::RADIUS_XS))
                        .icon_color(note_theme.button_fg)
                        .bg(note_theme.button_bg)
                        .border_color(note_theme.button_border)
                        .hover_bg(note_theme.button_bg)
                        .hover_fg(note_theme.button_fg)
                        .on_click(move |_, window, cx| {
                            minimize_view.update(cx, |viewer, cx| {
                                viewer.escape_note(window, cx);
                            });
                        }),
                ),
            );

        let header = div()
            .id("note-title")
            .flex_none()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .pt(px(8.))
            .pb(px(6.))
            .bg(note_theme.title_bg)
            .border_b_1()
            .border_color(note_theme.title_border)
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    if let Some(draft) = &mut viewer.editor.draft {
                        draft.window.grab = Some(event.position - origin);
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(note_theme.text_heading)
                            .truncate()
                            .child(title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(note_theme.text_secondary)
                            .truncate()
                            .child(author),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(3.))
                    .child(header_actions)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(note_theme.text_dim)
                            .whitespace_nowrap()
                            .child(date),
                    ),
            );

        let field_slot = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .px(px(10.))
            .py(px(8.))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&field_focus, cx);
            })
            .child(draft.field.clone());

        let note = div()
            .on_children_prepainted(move |bounds, _, cx| {
                view.update(cx, |viewer, _| {
                    viewer
                        .edit_buttons
                        .extend(["note-title", "note-field"].into_iter().zip(bounds));
                });
            })
            .id("note-window")
            .debug_selector(|| "note-window".into())
            .role(Role::Group)
            .aria_label(format!("{title} · {details}"))
            .absolute()
            .left(offset.x)
            .top(offset.y)
            .w(frame.size.width)
            .h(frame.size.height)
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(tokens::RADIUS_MD))
            .shadow_lg()
            .bg(note_theme.bg)
            .border_1()
            .border_color(note_theme.border)
            .when(!moving, |s| s.occlude())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(field_slot)
            .when_some(note_notice, |el, message| {
                el.child(
                    div()
                        .id("note-window-status")
                        .role(Role::Status)
                        .flex_none()
                        .px(px(10.))
                        .pb(px(4.))
                        .text_xs()
                        .text_color(note_theme.text_status)
                        .truncate()
                        .child(message),
                )
            })
            .child(Self::note_actions(draft, note_theme, cx));

        let card_bounds = Bounds {
            origin,
            size: frame.size,
        };
        let pin_size = tokens::NOTE_ANCHOR_SIZE;
        let pin_radius = pin_size * 0.5;
        let (connector, new_pin) = if let Some(corners) = marker_corners {
            let mut cx_sum = 0.0_f32;
            let mut cy_sum = 0.0_f32;
            for corner in corners {
                cx_sum += f32::from(corner.x);
                cy_sum += f32::from(corner.y);
            }
            let marker_center = point(px(cx_sum * 0.25), px(cy_sum * 0.25));
            let in_pane = pane.contains(&marker_center);
            let connector = in_pane.then(|| {
                let edge = closest_point_on_rect(card_bounds, marker_center);
                let dx = f32::from(marker_center.x - edge.x);
                let dy = f32::from(marker_center.y - edge.y);
                let dist = (dx * dx + dy * dy).sqrt();
                let target = if dist > pin_radius + 1.0 {
                    point(
                        marker_center.x - px(dx / dist * pin_radius),
                        marker_center.y - px(dy / dist * pin_radius),
                    )
                } else {
                    edge
                };
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        paint_dashed_connector(window, edge, target, note_theme.border);
                    },
                )
                .absolute()
                .inset_0()
            });
            let pin = (is_new_sticky && in_pane).then(|| {
                let pin_offset =
                    marker_center - pane.origin - point(px(pin_radius), px(pin_radius));
                div()
                    .id("note-draft-pin")
                    .debug_selector(|| "note-draft-pin".into())
                    .absolute()
                    .left(pin_offset.x)
                    .top(pin_offset.y)
                    .size(px(pin_size))
                    .rounded_full()
                    .border_1()
                    .border_color(note_theme.border)
                    .bg(note_theme.pin_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path("ph:chat-circle-dots")
                            .size(px(12.0))
                            .text_color(note_theme.pin_fg),
                    )
            });
            (connector, pin)
        } else {
            (None, None)
        };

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
                .children(connector)
                .children(new_pin)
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

    pub(super) fn note_actions(
        draft: &Draft,
        note_theme: NoteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let labels = active.strings.clone();
        let theme = Theme::new(active.dark);
        let view = cx.entity();
        let button =
            |key: &'static str,
             destructive: bool,
             action: fn(&mut Viewer, &mut Window, &mut Context<Viewer>),
             cx: &mut Context<Self>| {
                let label = SharedString::from(labels.text(key).to_owned());
                let (bg, border, fg) = if destructive {
                    (
                        note_theme.delete_bg,
                        note_theme.delete_border,
                        note_theme.delete_fg,
                    )
                } else {
                    (
                        note_theme.button_bg,
                        note_theme.button_border,
                        note_theme.button_fg,
                    )
                };
                div()
                    .id(key)
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(label.clone())
                    .px_2()
                    .py(px(3.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .text_xs()
                    .text_color(fg)
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        action(viewer, window, cx)
                    }))
            };
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .px(px(10.))
            .pt(px(4.))
            .pb(px(8.))
            .border_t_1()
            .border_color(note_theme.title_border)
            .on_children_prepainted(move |bounds, _, cx| {
                view.update(cx, |viewer, _| {
                    viewer.edit_buttons.extend(
                        ["note-commit", "note-cancel", "note-delete"]
                            .into_iter()
                            .zip(bounds),
                    );
                });
            })
            .child(button(
                "annotations.createNotes",
                false,
                Self::commit_note,
                cx,
            ))
            .child(button("common.cancel", false, Self::cancel_note, cx))
            .when(draft.note.markup_comment(), |bar| {
                bar.child(button(
                    "noteWindow.deleteNote",
                    true,
                    |viewer, window, cx| {
                        viewer.finish_note(super::FinishNote::DeleteComment, window, cx)
                    },
                    cx,
                ))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pilot_edit::NoteDraft,
        shell::{catalog, settings::Settings},
        viewport::tab::tests::editable_tab,
    };
    use gpui::Modifiers;
    use std::fs;

    #[gpui::test]
    fn sticky_note_actions_fit_inside_card_in_short_window_and_russian_with_markup_delete(
        cx: &mut gpui::TestAppContext,
    ) {
        // Short 320 px window with Russian labels, status notice, and markup comment
        // (all three buttons: Add note, Cancel, Delete note).
        let (dir, view, cx) = editable_tab("note-short-ru", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, size(px(640.), px(320.)));
        cx.update(|window, cx| {
            window.activate_window();
            cx.global_mut::<Settings>().active.strings =
                catalog::Strings::new(catalog::language("ru"));
            view.update(cx, |viewer, cx| {
                viewer.tab.sidebar = None;
                let doc = viewer.document.as_ref().unwrap();
                let mut edits = doc.edits.clone().unwrap();
                let rect = crate::pilot_edit::geometry::Rect {
                    left: 0.15,
                    top: 0.2,
                    width: 0.25,
                    height: 0.04,
                };
                let markup = crate::history::annotations::Entity {
                    identity: crate::history::annotations::Identity {
                        id: "markup-1".into(),
                        pdf_ref: None,
                    },
                    kind: Kind::TextMarkup,
                    page_index: 0,
                    revision: 0,
                    persisted_revision: -1,
                    deleted: false,
                    author: Some("Tester".into()),
                    materialized: false,
                    fields: serde_json::json!({
                        "subtype": "Highlight",
                        "quadPoints": [rect],
                        "color": "#f59e0b",
                        "contents": "Existing comment",
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                };
                edits.import(vec![markup.clone()], "rev-1").unwrap();
                let mut draft = NoteDraft::editing(&markup).unwrap();
                draft.text = "Комментарий".into();
                edits.accept_sticky(draft.clone()).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.open_sticky_draft(Ok(draft), window, cx);
                viewer.editor.feedback_key("noteWindow.writeNote");
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let card = cx.debug_bounds("note-window").expect("note-window bounds");
        let buttons = cx.read(|cx| view.read(cx).edit_buttons.clone());
        for name in ["note-commit", "note-cancel", "note-delete"] {
            let bounds = buttons
                .iter()
                .rev()
                .find(|(id, _)| *id == name)
                .map(|(_, bounds)| *bounds)
                .unwrap_or_else(|| panic!("missing button bounds for {name}"));
            assert!(
                bounds.bottom() <= card.bottom() + px(1.),
                "{name} sticks out below card: button bottom {:?} > card bottom {:?}",
                bounds.bottom(),
                card.bottom()
            );
            assert!(
                bounds.right() <= card.right() + px(1.),
                "{name} sticks out past card right: {:?} > {:?}",
                bounds.right(),
                card.right()
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sticky_note_header_minimize_uses_escape_rule_and_delete_removes_existing_note(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("note-header-actions", cx);
        cx.simulate_accessibility_activation();
        // 1. Open a brand-new sticky note: header delete is hidden, page marker corners exist.
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_sticky_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let draft = viewer.editor.draft.as_ref().unwrap();
            assert!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .note_marker_corners(&draft.note)
                    .is_some(),
                "new sticky note must expose page marker corners while writing"
            );
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(!tree.contains("note-header-delete"));
            assert!(tree.contains("note-minimize"));
        });
        // Type text and click Minimize: Escape rule commits changed text.
        cx.simulate_input("Keep on minimize");
        cx.run_until_parked();
        let min_btn = cx.debug_bounds("note-minimize").unwrap().center();
        cx.simulate_click(min_btn, Modifiers::none());
        cx.run_until_parked();
        let saved_id = cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.editor.composing());
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            let note = edits.live().find(|e| e.kind == Kind::Note).unwrap();
            assert_eq!(note.fields["contents"], "Keep on minimize");
            note.identity.id.clone()
        });
        // 2. Reopen existing note: header delete is shown, clicking it removes the note.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let saved = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .get(&saved_id)
                    .unwrap()
                    .clone();
                let draft = NoteDraft::editing(&saved).unwrap();
                viewer.open_sticky_draft(Ok(draft), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let del_btn = cx
            .debug_bounds("note-header-delete")
            .expect("existing note must show header delete button")
            .center();
        cx.simulate_click(del_btn, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.editor.composing());
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(
                edits.get(&saved_id).is_none(),
                "header delete must remove the existing sticky note"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn open_sticky_note_exposes_round_pin_and_live_inspector_color_editing(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{styles::Target, tab::Panel};

        let (dir, view, cx) = editable_tab("note-live-inspector", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_sticky_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // New sticky note shows the round page pin and Selected inspector with colour swatches.
        assert!(
            cx.debug_bounds("note-draft-pin").is_some(),
            "new sticky note must render its round pin marker while writing"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            let controls = viewer
                .style_controls(cx)
                .expect("open sticky note must show live inspector controls");
            assert_eq!(controls.target, Target::Selected);
            assert!(controls.has_color);
            assert_eq!(viewer.current_color(cx), Some("#f59e0b"));
        });

        // Typing and picking a new colour recolours the draft live without losing text.
        cx.simulate_input("Colored note");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.pick_color("#ef4444", cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.current_color(cx), Some("#ef4444"));
            assert_eq!(viewer.note_draft(cx).unwrap().text, "Colored note");
        });

        // Committing keeps the recoloured sticky note, and reopening + recolouring updates live.
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        cx.run_until_parked();
        let saved_id = cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            let note = edits.live().find(|e| e.kind == Kind::Note).unwrap();
            assert_eq!(note.fields["color"], "#ef4444");
            assert_eq!(note.fields["contents"], "Colored note");
            note.identity.id.clone()
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let saved = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .get(&saved_id)
                    .unwrap()
                    .clone();
                viewer.open_sticky_draft(Ok(NoteDraft::editing(&saved).unwrap()), window, cx);
            });
        });
        cx.run_until_parked();
        // Typing into an existing note then recolouring keeps the typed text and updates history.
        cx.simulate_input(" edited");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.pick_color("#2563eb", cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.current_color(cx), Some("#2563eb"));
            assert_eq!(
                viewer.note_draft(cx).unwrap().text,
                "Colored note edited",
                "typed edits on an existing note must survive live recolouring"
            );
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert_eq!(edits.get(&saved_id).unwrap().fields["color"], "#2563eb");
        });

        // A read-only sticky draft reports read_only in style_controls and refuses recolouring.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.commit_note(window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let mut ro = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .get(&saved_id)
                    .unwrap()
                    .clone();
                ro.fields
                    .insert("readOnly".into(), serde_json::Value::Bool(true));
                viewer.open_sticky_draft(Ok(NoteDraft::editing(&ro).unwrap()), window, cx);
                let controls = viewer.style_controls(cx).unwrap();
                assert!(controls.read_only);
                assert!(!controls.has_color);
                viewer.pick_color("#16a34a", cx);
                assert_eq!(viewer.current_color(cx), Some("#2563eb"));
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn committed_sticky_note_pin_is_clickable_across_its_painted_radius_at_50_and_200_percent_zoom(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::Zoom;

        let (dir, view, cx) = editable_tab("note-pin-zoom-hit", cx);
        let saved_id = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let mut draft = NoteDraft::sticky(0, page, [240., 420.], "#f59e0b").unwrap();
                draft.text = "Zoom hit".into();
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.accept_sticky(draft).unwrap();
                let id = edits
                    .live()
                    .find(|e| e.kind == Kind::Note)
                    .unwrap()
                    .identity
                    .id
                    .clone();
                viewer.commit_edits(edits, cx);
                viewer.editor.tool = None;
                let _ = window;
                id
            })
        });
        cx.run_until_parked();

        for scale in [0.5_f64, 2.0_f64] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.zoom = Zoom::Manual(scale);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            let center = cx.read(|cx| {
                let viewer = view.read(cx);
                let doc = viewer.document.as_ref().unwrap();
                let entity = doc.edits.as_ref().unwrap().get(&saved_id).unwrap();
                doc.note_pin_center(entity).expect("note pin center")
            });
            let near_edge = tokens::NOTE_ANCHOR_SIZE * 0.5 - 1.5;
            for offset in [
                point(px(0.), px(0.)),
                point(px(near_edge), px(0.)),
                point(px(-near_edge), px(0.)),
                point(px(0.), px(near_edge)),
                point(px(0.), px(-near_edge)),
            ] {
                let target = center + offset;
                let hit = cx.read(|cx| {
                    view.read(cx)
                        .document
                        .as_ref()
                        .unwrap()
                        .entity_at(target)
                        .map(|entity| entity.identity.id.clone())
                });
                assert_eq!(
                    hit.as_deref(),
                    Some(saved_id.as_str()),
                    "note pin edge {offset:?} must hit at zoom {scale}"
                );
            }
        }
        let _ = fs::remove_dir_all(dir);
    }
}
