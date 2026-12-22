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

#[derive(Clone, Copy)]
struct ResizeGrab {
    origin: Point<Pixels>,
    start_pointer: Point<Pixels>,
    start_size: Size<Pixels>,
}

#[derive(Default)]
pub(super) struct Position {
    anchor: Option<Point<f32>>,
    size: Option<Size<Pixels>>,
    grab: Option<Point<Pixels>>,
    resize: Option<ResizeGrab>,
}

/// Stable's `PdfNoteTooltip` state for one viewer: follows the note marker under
/// the pointer (after `ui::TOOLTIP_DELAY`) or keyboard focus (immediately),
/// suppresses after a press until the pointer leaves, and respects per-App
/// tooltip dismissal from `#2920`.
#[derive(Default)]
pub(in crate::viewport) struct NoteTooltip {
    hovered: Option<String>,
    shown: Option<String>,
    suppressed: Option<String>,
    keyboard_focused: Option<String>,
    delay: Option<gpui::Task<()>>,
}

impl NoteTooltip {
    pub(in crate::viewport) fn clear_keyboard(&mut self) {
        self.keyboard_focused = None;
    }

    pub(in crate::viewport) fn keyboard_focused_id(&self) -> Option<&str> {
        self.keyboard_focused.as_deref()
    }

    /// Closes any visible or pending tooltip on scroll/zoom without losing
    /// track of which marker the pointer rests on so it stays closed until
    /// the pointer moves.
    pub(in crate::viewport) fn dismiss_on_viewport_change(&mut self) {
        self.delay = None;
        self.shown = None;
        self.keyboard_focused = None;
        if let Some(id) = self.hovered.clone() {
            self.suppressed = Some(id);
        }
    }
}

/// Formats note text identically to `PdfNoteTooltip.vue`: trimmed, truncated to
/// 57 characters plus `"..."` when longer than 60 characters, or `empty_label`.
pub(super) fn format_note_tooltip_text(contents: &str, empty_label: &str) -> String {
    let trimmed = contents.trim();
    if trimmed.is_empty() {
        return empty_label.to_owned();
    }
    if trimmed.chars().count() <= 60 {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(57).collect();
    format!("{prefix}...")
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

    /// Updates note-marker hover tooltip state for `position`. Works in both
    /// Hand and Select modes for saved and unsaved notes.
    pub(in crate::viewport) fn note_tooltip_hover(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.capture.active()
            || self.area_armed
            || self.drag.is_some()
            || self.editor.carry.is_some()
            || self.editor.tool.is_some_and(super::Tool::markup)
        {
            self.note_tooltip_leave(cx);
            return;
        }
        let hit = self
            .document
            .as_ref()
            .and_then(|doc| doc.note_entity_at(position))
            .map(|entity| entity.identity.id.clone());
        let Some(id) = hit else {
            self.note_tooltip_leave(cx);
            return;
        };
        if self.editor.note_tooltip.hovered.as_deref() == Some(id.as_str()) {
            return;
        }
        self.editor.note_tooltip.hovered = Some(id.clone());
        self.editor.note_tooltip.shown = None;
        self.editor.note_tooltip.keyboard_focused = None;
        self.editor.note_tooltip.delay = None;
        if self.editor.note_tooltip.suppressed.as_deref() != Some(id.as_str()) {
            self.editor.note_tooltip.suppressed = None;
        }
        ui::arm_tooltips(cx);
        if self.editor.note_tooltip.suppressed.as_deref() == Some(id.as_str())
            || self.note_is_open(&id)
        {
            cx.notify();
            return;
        }
        let target = id.clone();
        self.editor.note_tooltip.delay = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(ui::TOOLTIP_DELAY).await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.editor.note_tooltip.hovered.as_deref() != Some(target.as_str())
                    || viewer.editor.note_tooltip.suppressed.as_deref() == Some(target.as_str())
                    || viewer.note_is_open(&target)
                    || ui::is_dismissed(cx)
                    || ui::menu::any_open(cx)
                {
                    return;
                }
                viewer.editor.note_tooltip.shown = Some(target);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(in crate::viewport) fn note_tooltip_leave(&mut self, cx: &mut Context<Self>) {
        let had_state = self.editor.note_tooltip.hovered.is_some()
            || self.editor.note_tooltip.shown.is_some()
            || self.editor.note_tooltip.suppressed.is_some()
            || self.editor.note_tooltip.delay.is_some();
        if !had_state {
            return;
        }
        self.editor.note_tooltip.hovered = None;
        self.editor.note_tooltip.shown = None;
        self.editor.note_tooltip.suppressed = None;
        self.editor.note_tooltip.delay = None;
        cx.notify();
    }

    pub(in crate::viewport) fn suppress_note_tooltip(&mut self, id: &str, cx: &mut Context<Self>) {
        self.editor.note_tooltip.suppressed = Some(id.to_owned());
        self.editor.note_tooltip.shown = None;
        self.editor.note_tooltip.keyboard_focused = None;
        self.editor.note_tooltip.delay = None;
        ui::dismiss_active_tooltips(cx);
        cx.notify();
    }

    pub(in crate::viewport) fn dismiss_note_tooltip(&mut self, cx: &mut Context<Self>) {
        self.editor.note_tooltip.dismiss_on_viewport_change();
        ui::dismiss_active_tooltips(cx);
    }

    pub(in crate::viewport) fn focus_note_marker_keyboard(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
    ) {
        self.editor.note_tooltip.delay = None;
        self.editor.note_tooltip.shown = None;
        self.editor.note_tooltip.suppressed = None;
        ui::arm_tooltips(cx);
        self.editor.note_tooltip.keyboard_focused = Some(id);
        cx.notify();
    }

    fn note_is_open(&self, id: &str) -> bool {
        self.editor
            .draft
            .as_ref()
            .is_some_and(|draft| draft.note.id() == id)
    }

    /// Renders `PdfNoteTooltip` for the hovered or keyboard-focused note marker.
    pub(in crate::viewport) fn note_marker_tooltip(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<AnyElement> {
        let id = self
            .editor
            .note_tooltip
            .keyboard_focused
            .as_deref()
            .filter(|_| self.focus.is_focused(window))
            .or(self.editor.note_tooltip.shown.as_deref())?;
        if self.note_is_open(id) || ui::is_dismissed(cx) || ui::menu::any_open(cx) {
            return None;
        }
        let doc = self.document.as_ref()?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let entity = doc.edits.as_ref()?.get(id)?;
        if entity.kind != Kind::Note {
            return None;
        }
        let center = doc.note_pin_center(entity)?;
        if !pane.contains(&center) {
            return None;
        }
        let half = px(tokens::NOTE_ANCHOR_SIZE * 0.5);
        let marker_bounds =
            Bounds::from_corners(center - point(half, half), center + point(half, half));
        let contents = entity
            .fields
            .get("contents")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let empty_label = cx
            .global::<Settings>()
            .active
            .strings
            .text("annotations.emptyNote");
        let label = SharedString::from(format_note_tooltip_text(contents, empty_label));
        ui::note_tooltip_overlay(label, marker_bounds, window.viewport_size().width, cx)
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
        let desired = draft
            .window
            .size
            .unwrap_or(size(px(NOTE_DEFAULT_WIDTH), px(NOTE_DEFAULT_HEIGHT)));
        let max_w = (pane.size.width - px(16.)).max(px(1.));
        let max_h = (pane.size.height - px(16.)).max(px(1.));
        let min_w = px(NOTE_MIN_WIDTH).min((pane.size.width - px(8.)).max(px(1.)));
        let min_h = px(NOTE_MIN_HEIGHT).min((pane.size.height - px(8.)).max(px(1.)));
        let frame = Frame {
            page,
            pane,
            size: size(
                desired.width.min(max_w).max(min_w).round(),
                desired.height.min(max_h).max(min_h).round(),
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
        let resizing = draft.window.resize.is_some();

        let existing_note = doc
            .edits
            .as_ref()
            .is_some_and(|edits| edits.get(draft.note.id()).is_some());
        let is_new_sticky = draft.note.annotation().kind == Kind::Note && !existing_note;
        let save_existing_label =
            existing_note && (!draft.note.markup_comment() || !draft.note.text.trim().is_empty());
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
        #[cfg(target_os = "linux")]
        let field_slot = {
            let paste_field = draft.field.clone();
            field_slot.on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                paste_field.update(cx, |field, cx| {
                    field.paste_primary_at(event.position, window, cx);
                });
            })
        };

        let resize_grip = div()
            .id("note-resize-grip")
            .debug_selector(|| "note-resize-grip".into())
            .absolute()
            .right_0()
            .bottom_0()
            .size(px(14.))
            .cursor(CursorStyle::ResizeUpLeftDownRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Some(draft) = &mut viewer.editor.draft {
                        draft.window.grab = None;
                        draft.window.resize = Some(ResizeGrab {
                            origin,
                            start_pointer: event.position,
                            start_size: frame.size,
                        });
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let grip_ink = note_theme.border.opacity(0.85);
                        for inset in [3.5_f32, 7.5_f32] {
                            let p0 = point(bounds.right() - px(inset), bounds.bottom() - px(2.5));
                            let p1 = point(bounds.right() - px(2.5), bounds.bottom() - px(inset));
                            let mut path = PathBuilder::stroke(px(1.2));
                            path.add_polygon(&[p0, p1], false);
                            if let Ok(path) = path.build() {
                                window.paint_path(path, grip_ink);
                            }
                        }
                    },
                )
                .size_full(),
            );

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
            .when(!moving && !resizing, |s| s.occlude())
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
            .child(Self::note_actions(
                draft,
                save_existing_label,
                note_theme,
                cx,
            ))
            .child(resize_grip);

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
                .when(resizing, |s| {
                    s.occlude().cursor(CursorStyle::ResizeUpLeftDownRight)
                })
                .on_mouse_move(cx.listener(move |viewer, event: &MouseMoveEvent, _, cx| {
                    viewer.drag_note_window(frame, event.position, event.dragging(), cx);
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.drag_note_window(frame, event.position, false, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.drag_note_window(frame, event.position, false, cx);
                    }),
                )
                .children(connector)
                .children(new_pin)
                .child(note)
                .into_any_element(),
        )
    }

    fn drag_note_window(
        &mut self,
        frame: Frame,
        pointer: Point<Pixels>,
        held: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = &mut self.editor.draft else {
            return;
        };
        if let Some(grab) = draft.window.grab {
            draft.window.anchor = Some(frame.anchor(frame.clamp(pointer - grab)));
            if !held {
                draft.window.grab = None;
            }
            self.rested = false;
            cx.notify();
            return;
        }
        if let Some(resize) = draft.window.resize {
            let min_w = px(NOTE_MIN_WIDTH).min((frame.pane.size.width - px(8.)).max(px(1.)));
            let min_h = px(NOTE_MIN_HEIGHT).min((frame.pane.size.height - px(8.)).max(px(1.)));
            let max_w = (frame.pane.right() - px(8.) - resize.origin.x).max(min_w);
            let max_h = (frame.pane.bottom() - px(8.) - resize.origin.y).max(min_h);
            let delta = pointer - resize.start_pointer;
            let next_w = (resize.start_size.width + delta.x)
                .clamp(min_w, max_w)
                .round();
            let next_h = (resize.start_size.height + delta.y)
                .clamp(min_h, max_h)
                .round();
            draft.window.size = Some(size(next_w, next_h));
            draft.window.anchor = Some(frame.anchor(resize.origin));
            if !held {
                draft.window.resize = None;
            }
            self.rested = false;
            cx.notify();
        }
    }

    pub(super) fn note_actions(
        draft: &Draft,
        existing_note: bool,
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
            .pl(px(10.))
            .pr(px(20.))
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
                if existing_note {
                    "toolbar.save"
                } else {
                    "annotations.createNotes"
                },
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
        viewport::{Zoom, tab::tests::editable_tab},
    };
    use gpui::{Modifiers, VisualTestContext};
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
                    image_data: None,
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

        for scale in [0.5_f64, 2.0_f64, 2.77_f64] {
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
            // Outside the fixed 24 px pin must NOT hit even at 277% zoom.
            let outside = center + point(px(tokens::NOTE_ANCHOR_SIZE * 0.5 + 3.0), px(0.));
            let miss = cx.read(|cx| {
                view.read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .entity_at(outside)
                    .map(|entity| entity.identity.id.clone())
            });
            assert_eq!(
                miss, None,
                "points outside the constant 24 px pin must not hit at zoom {scale}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn format_note_tooltip_text_matches_stable_truncation_empty_and_rtl() {
        assert_eq!(format_note_tooltip_text("", "Empty note"), "Empty note");
        assert_eq!(
            format_note_tooltip_text("   \n\t ", "Empty note"),
            "Empty note"
        );
        let exact60 = "a".repeat(60);
        assert_eq!(format_note_tooltip_text(&exact60, "Empty note"), exact60);
        let over60 = format!("  {}  ", "b".repeat(61));
        assert_eq!(
            format_note_tooltip_text(&over60, "Empty note"),
            format!("{}...", "b".repeat(57))
        );
        let rtl = "مرحبا بالعالم هذه ملاحظة طويلة باللغة العربية للتحقق من العرض الصحيح";
        let rtl_formatted = format_note_tooltip_text(rtl, "Empty note");
        assert!(rtl_formatted.ends_with("..."));
        assert_eq!(rtl_formatted.chars().count(), 60);
        let unbroken = "W".repeat(80);
        assert_eq!(
            format_note_tooltip_text(&unbroken, "Empty note"),
            format!("{}...", "W".repeat(57))
        );
    }

    #[gpui::test]
    fn note_marker_click_shift_click_drag_keyboard_and_save_button_work_in_hand_and_select_modes(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::MouseButton;
        let (dir, view, cx) = editable_tab("note-marker-modes", cx);
        cx.simulate_accessibility_activation();
        let note_id = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let mut draft = NoteDraft::sticky(0, page, [200., 660.], "#f59e0b").unwrap();
                draft.text = "Initial note".into();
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

        let note_window_json = |tree_json: &str| -> String {
            let root: serde_json::Value = serde_json::from_str(tree_json).unwrap();
            let nodes = root["nodes"].as_object().expect("a11y nodes map");
            let card = nodes
                .values()
                .find(|node| {
                    node.get("element_id").and_then(|v| v.as_str()) == Some("Name(\"note-window\")")
                })
                .expect("note-window node in a11y tree");
            let labels: Vec<&str> = card["children"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().and_then(|key| nodes.get(key)))
                .filter_map(|child| child["aria"]["label"].as_str())
                .collect();
            serde_json::to_string(&labels).unwrap()
        };

        // New sticky note card uses "Add note" (`annotations.createNotes`).
        let new_tree = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let placed = NoteDraft::sticky(0, page, [120., 660.], "#f59e0b");
                viewer.open_sticky_draft(placed, window, cx);
            });
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        let new_card = note_window_json(&new_tree);
        assert!(
            new_card.contains("\"Add note\"") && !new_card.contains("\"Save\""),
            "new note card must label primary button Add note: {new_card}"
        );
        cx.update(|window, cx| view.update(cx, |v, cx| v.cancel_note(window, cx)));
        cx.run_until_parked();

        for hand in [true, false] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.hand = hand;
                    viewer.editor.tool = None;
                    viewer.editor.select(None);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            let pin = cx.read(|cx| {
                let viewer = view.read(cx);
                let doc = viewer.document.as_ref().unwrap();
                let entity = doc.edits.as_ref().unwrap().get(&note_id).unwrap();
                let pin = doc.note_pin_center(entity).expect("pin center");
                assert!(
                    viewer.page_hitbox.as_ref().unwrap().bounds.contains(&pin),
                    "test pin {pin:?} must lie inside visible viewport"
                );
                pin
            });

            // Hover over pin shows PointingHand (never OpenHand/ClosedHand).
            cx.simulate_mouse_move(pin, None, Modifiers::none());
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            assert_eq!(
                cx.read(|cx| view.read(cx).page_cursor_at(pin)),
                CursorStyle::PointingHand,
                "hand={hand} cursor over note marker must be PointingHand"
            );

            // 1. Shift-click selects only and does not open.
            cx.simulate_mouse_down(pin, MouseButton::Left, Modifiers::shift());
            cx.simulate_mouse_up(pin, MouseButton::Left, Modifiers::shift());
            cx.run_until_parked();
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(
                    !v.editor.composing(),
                    "Shift-click must not open note (hand={hand})"
                );
                assert_eq!(v.editor.selected, vec![note_id.clone()]);
            });

            // 2. Space on selected note marker opens it, and existing note button says "Save".
            cx.simulate_keystrokes("space");
            cx.run_until_parked();
            let existing_tree = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json().unwrap()
            });
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(
                    v.editor.composing(),
                    "Space must open selected note (hand={hand})"
                );
            });
            let existing_card = note_window_json(&existing_tree);
            assert!(
                existing_card.contains("\"Save\"") && !existing_card.contains("\"Add note\""),
                "existing note card must label primary button Save: {existing_card}"
            );
            cx.update(|window, cx| view.update(cx, |v, cx| v.cancel_note(window, cx)));
            cx.run_until_parked();

            // 3. Single click opens note.
            cx.simulate_mouse_down(pin, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(pin, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            cx.read(|cx| {
                assert!(
                    view.read(cx).editor.composing(),
                    "single click on marker must open note (hand={hand})"
                );
            });
            cx.update(|window, cx| view.update(cx, |v, cx| v.cancel_note(window, cx)));
            cx.run_until_parked();

            // 4. Dragging past 6 px threshold moves the note and does NOT open it or pan.
            let before_pos = cx.read(|cx| {
                view.read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .get(&note_id)
                    .unwrap()
                    .fields["position"]
                    .clone()
            });
            let before_scroll = cx.read(|cx| view.read(cx).scroll);
            let dragged = pin + point(px(28.), px(18.));
            cx.simulate_mouse_down(pin, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(dragged, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(dragged, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(
                    !v.editor.composing(),
                    "dragging note past threshold must not open note (hand={hand})"
                );
                assert_eq!(
                    v.scroll, before_scroll,
                    "dragging note in hand={hand} must not pan the page"
                );
                let after_pos = &v
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .get(&note_id)
                    .unwrap()
                    .fields["position"];
                assert_ne!(after_pos, &before_pos, "drag must move note (hand={hand})");
            });

            // 5. Enter on selected note marker opens it.
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            cx.read(|cx| {
                assert!(
                    view.read(cx).editor.composing(),
                    "Enter must open selected note (hand={hand})"
                );
            });
            cx.update(|window, cx| view.update(cx, |v, cx| v.cancel_note(window, cx)));
            cx.run_until_parked();
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn clicking_open_note_and_switching_to_second_note_saves_half_typed_text(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::MouseButton;
        let (dir, view, cx) = editable_tab("note-switch-save", cx);
        let (id_a, id_b) = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let mut a = NoteDraft::sticky(0, page, [100., 680.], "#f59e0b").unwrap();
                a.text = "Alpha".into();
                let mut b = NoteDraft::sticky(0, page, [480., 680.], "#3b82f6").unwrap();
                b.text = "Beta".into();
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.accept_sticky(a).unwrap();
                edits.accept_sticky(b).unwrap();
                let notes: Vec<String> = edits
                    .live()
                    .filter(|e| e.kind == Kind::Note)
                    .map(|e| e.identity.id.clone())
                    .collect();
                viewer.commit_edits(edits, cx);
                viewer.hand = true;
                viewer.editor.tool = None;
                (notes[0].clone(), notes[1].clone())
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let (pin_a, pin_b) = cx.read(|cx| {
            let viewer = view.read(cx);
            let pane = viewer.page_hitbox.as_ref().unwrap().bounds;
            let doc = viewer.document.as_ref().unwrap();
            let edits = doc.edits.as_ref().unwrap();
            let pin_a = doc.note_pin_center(edits.get(&id_a).unwrap()).unwrap();
            let pin_b = doc.note_pin_center(edits.get(&id_b).unwrap()).unwrap();
            assert!(pane.contains(&pin_a) && pane.contains(&pin_b));
            (pin_a, pin_b)
        });

        // Click A -> opens A; type half-typed edit.
        cx.simulate_mouse_down(pin_a, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(pin_a, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.simulate_input(" edited");
        cx.run_until_parked();

        // Click A's marker while A is already open -> stays open with edited text.
        cx.simulate_mouse_down(pin_a, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(pin_a, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let draft = view.read(cx).editor.sticky_draft().expect("A stays open");
            assert_eq!(draft.id(), id_a);
            let field_text = view
                .read(cx)
                .editor
                .note_draft(cx)
                .expect("A draft text")
                .text;
            assert_eq!(field_text, "Alpha edited");
        });

        // Click B's marker while A has half-typed text -> saves A and opens B.
        cx.simulate_mouse_down(pin_b, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(pin_b, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            let saved_a = v
                .document
                .as_ref()
                .unwrap()
                .edits
                .as_ref()
                .unwrap()
                .get(&id_a)
                .unwrap();
            assert_eq!(
                saved_a.fields["contents"], "Alpha edited",
                "switching to second note must save half-typed edits on first note"
            );
            let draft_b = v.editor.sticky_draft().expect("B should now be open");
            assert_eq!(draft_b.id(), id_b);
            assert_eq!(v.editor.note_draft(cx).unwrap().text, "Beta");
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn hand_mode_keeps_labels_shapes_highlights_and_links_as_pan_like_stable(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::annotations::{Entity, Identity};
        use crate::selection::tests::linked_page;
        use gpui::MouseButton;
        use serde_json::json;

        let (dir, view, cx) = editable_tab("hand-non-note", cx);
        let (label_pt, shape_pt, highlight_pt, link_pt, empty_pt) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.hand = true;
                viewer.zoom = Zoom::Manual(2.0);
                viewer.editor.tool = None;
                let doc = viewer.document.as_mut().unwrap();
                let place = doc.text.placement(1).unwrap();
                doc.text = linked_page(json!([
                    {"subtype": "Link", "id": "lnk1", "rect": [100, 680, 180, 720], "dest": [1]}
                ]));
                doc.text.place(std::iter::once(place));
                let mut edits = doc.edits.clone().unwrap();
                let make = |id: &str, kind: Kind, fields: serde_json::Value| Entity {
                    kind,
                    identity: Identity {
                        id: id.into(),
                        pdf_ref: Some(format!("{id}R")),
                    },
                    page_index: 0,
                    revision: 0,
                    persisted_revision: 0,
                    deleted: false,
                    author: None,
                    materialized: true,
                    image_data: None,
                    fields: fields.as_object().unwrap().clone(),
                };
                edits
                    .import(
                        vec![
                            make(
                                "lbl1",
                                Kind::TextBox,
                                json!({"text": "Label", "rect": {"left": 0.1, "top": 0.2, "width": 0.25, "height": 0.08}, "fontSize": 14.0, "color": "#111827"}),
                            ),
                            make(
                                "shp1",
                                Kind::Shape,
                                json!({"tool": "rectangle", "rect": {"left": 0.5, "top": 0.2, "width": 0.2, "height": 0.1}, "strokeColor": "#ef4444", "strokeWidth": 2.0, "opacity": 1.0}),
                            ),
                            make(
                                "hl1",
                                Kind::TextMarkup,
                                json!({"subtype": "Highlight", "contents": "Highlight comment", "color": "#ffd400", "opacity": 0.5, "quadPoints": [{"left": 0.1, "top": 0.4, "width": 0.3, "height": 0.05}]}),
                            ),
                        ],
                        "rev-hand",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                cx.notify();
            });
            window.draw(cx).clear(cx);
            view.read_with(cx, |viewer, _| {
                let doc = viewer.document.as_ref().unwrap();
                let place = doc.text.placement(1).unwrap();
                let page = doc.pages[0];
                let to_win = |u: f64, v: f64| {
                    let [x, y] = crate::pilot_edit::geometry::pdf_point(page, [u, v]);
                    let [a, b, c, d, e, f] = place.matrix;
                    point(px((a * x + c * y + e) as f32), px((b * x + d * y + f) as f32))
                };
                let [a, _, _, d, e, f] = place.matrix;
                let link_pt = point(px((a * 140. + e) as f32), px((d * 700. + f) as f32));
                let pane = viewer.page_hitbox.as_ref().unwrap().bounds;
                let pts = (
                    to_win(0.2, 0.24),
                    to_win(0.6, 0.25),
                    to_win(0.2, 0.42),
                    link_pt,
                    to_win(0.85, 0.25),
                );
                for pt in [pts.0, pts.1, pts.2, pts.3, pts.4] {
                    assert!(pane.contains(&pt), "test point {pt:?} outside pane {pane:?}");
                }
                pts
            })
        });

        for (name, pt) in [
            ("label", label_pt),
            ("shape", shape_pt),
            ("highlight", highlight_pt),
            ("link", link_pt),
            ("empty", empty_pt),
        ] {
            cx.simulate_mouse_move(pt, None, Modifiers::none());
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            assert_eq!(
                cx.read(|cx| view.read(cx).page_cursor_at(pt)),
                CursorStyle::OpenHand,
                "Hand mode cursor over {name} must stay OpenHand"
            );
            let before_scroll = cx.read(|cx| view.read(cx).scroll);
            cx.simulate_mouse_down(pt, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(
                pt + point(px(0.), px(-40.)),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_up(
                pt + point(px(0.), px(-40.)),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.run_until_parked();
            cx.read(|cx| {
                let v = view.read(cx);
                assert!(
                    !v.editor.composing() && v.editor.selected.is_empty(),
                    "Hand mode over {name} must not select or open non-note annotations"
                );
                assert_ne!(
                    v.scroll, before_scroll,
                    "Hand mode drag starting on {name} must pan the page"
                );
            });
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.scroll.top = 0.0;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn note_marker_tooltip_hover_focus_dismiss_and_wrapping_match_stable(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::history::annotations::{Entity, Identity};
        use gpui::MouseButton;
        use serde_json::json;

        let (dir, view, cx) = editable_tab("note-tooltip", cx);
        cx.simulate_accessibility_activation();
        let unbroken = "W".repeat(80);
        let rtl = "مرحبا بالعالم هذه ملاحظة طويلة باللغة العربية للتحقق من العرض الصحيح";
        let (saved_id, rtl_id, empty_id) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.hand = true;
                viewer.editor.tool = None;
                let mut edits = viewer.document.as_ref().unwrap().edits.clone().unwrap();
                let make = |id: &str, left: f64, top: f64, contents: &str| Entity {
                    kind: Kind::Note,
                    identity: Identity {
                        id: id.into(),
                        pdf_ref: Some(format!("{id}R")),
                    },
                    page_index: 0,
                    revision: 0,
                    persisted_revision: 0,
                    deleted: false,
                    author: None,
                    materialized: true,
                    image_data: None,
                    fields: json!({
                        "contents": contents,
                        "position": {"left": left, "top": top, "width": 0.04, "height": 0.03},
                        "color": "#f59e0b",
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                };
                edits
                    .import(
                        vec![
                            make("n_long", 0.2, 0.2, &unbroken),
                            make("n_rtl", 0.5, 0.2, rtl),
                            make("n_empty", 0.8, 0.2, "   "),
                        ],
                        "rev-tip",
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                cx.notify();
            });
            window.draw(cx).clear(cx);
            (
                "n_long".to_owned(),
                "n_rtl".to_owned(),
                "n_empty".to_owned(),
            )
        });

        let pin_of = |id: &str, cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let doc = view.read(cx).document.as_ref().unwrap();
                doc.note_pin_center(doc.edits.as_ref().unwrap().get(id).unwrap())
                    .unwrap()
            })
        };
        let pin_long = pin_of(&saved_id, cx);
        let pin_rtl = pin_of(&rtl_id, cx);

        // Hover over saved note marker in Hand mode: not shown immediately, appears after TOOLTIP_DELAY.
        cx.simulate_mouse_move(pin_long, None, Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "hover tooltip must wait for TOOLTIP_DELAY"
        );
        cx.background_executor
            .advance_clock(ui::TOOLTIP_DELAY + std::time::Duration::from_millis(20));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let tip_bounds = cx
            .debug_bounds("note-marker-tooltip")
            .expect("hover tooltip must appear after delay");
        let win_size = cx.update(|window, _| window.viewport_size());
        let expected_top = pin_long.y + px(tokens::NOTE_ANCHOR_SIZE * 0.5 + 8.0);
        assert!(
            (f32::from(tip_bounds.origin.y) - f32::from(expected_top)).abs() <= 1.5,
            "tooltip must appear 8 px below marker (got {:?}, expected {:?})",
            tip_bounds.origin.y,
            expected_top
        );
        assert!(
            f32::from(tip_bounds.size.width) <= 354.0
                && tip_bounds.right() <= win_size.width - px(7.5),
            "long unbroken word must wrap inside max width and window bounds: {tip_bounds:?}"
        );

        // Press suppresses tooltip until pointer leaves.
        cx.simulate_mouse_down(pin_long, MouseButton::Left, Modifiers::shift());
        cx.simulate_mouse_up(pin_long, MouseButton::Left, Modifiers::shift());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "press must close tooltip"
        );
        cx.background_executor
            .advance_clock(ui::TOOLTIP_DELAY + std::time::Duration::from_millis(20));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "tooltip must stay closed after press until pointer leaves marker"
        );

        // Move off and onto RTL marker -> shows RTL text cleanly inside window.
        cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::none());
        cx.simulate_mouse_move(pin_rtl, None, Modifiers::none());
        cx.background_executor
            .advance_clock(ui::TOOLTIP_DELAY + std::time::Duration::from_millis(20));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let rtl_bounds = cx
            .debug_bounds("note-marker-tooltip")
            .expect("RTL tooltip must appear");
        assert!(rtl_bounds.right() <= win_size.width - px(7.5));

        // Scroll closes tooltip immediately.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.scroll_by(0.0, 20.0);
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "scroll must close tooltip"
        );

        // Hover empty note in Select mode -> shows "Empty note"; zoom closes it.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.hand = false;
                v.scroll.top = 0.0;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let pin_empty = pin_of(&empty_id, cx);
        cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::none());
        cx.simulate_mouse_move(pin_empty, None, Modifiers::none());
        cx.background_executor
            .advance_clock(ui::TOOLTIP_DELAY + std::time::Duration::from_millis(20));
        cx.run_until_parked();
        let empty_tree = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_some(),
            "empty note tooltip must appear"
        );
        assert!(empty_tree.contains("\"Empty note\""));
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.zoom_to(Zoom::Manual(1.5), (0., 0.));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "zoom must close tooltip"
        );

        // Keyboard Tab focus onto marker shows tooltip AT ONCE (no hover delay),
        // and opening the note hides its tooltip.
        cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::none());
        cx.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_some(),
            "keyboard focus on note marker must show tooltip immediately"
        );
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(view.read_with(cx, |v, _| v.editor.composing()));
        assert!(
            cx.debug_bounds("note-marker-tooltip").is_none(),
            "tooltip must never appear while that note is open"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sticky_note_window_can_be_enlarged_shrunk_and_clamped_to_pane(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::MouseButton;

        let (dir, view, cx) = editable_tab("note-resize", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, size(px(1200.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.tab.sidebar = None;
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [80., 680.], "#f59e0b");
                viewer.open_sticky_draft(draft, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let initial = cx.debug_bounds("note-window").expect("initial note-window");
        assert!((f32::from(initial.size.width) - NOTE_DEFAULT_WIDTH).abs() <= 1.0);
        assert!((f32::from(initial.size.height) - NOTE_DEFAULT_HEIGHT).abs() <= 1.0);

        // 1. Drag corner grip down-right -> enlarges note window while keeping top-left pinned.
        let grip = cx
            .debug_bounds("note-resize-grip")
            .expect("resize grip")
            .center();
        let bigger_to = grip + point(px(180.), px(140.));
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(bigger_to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(bigger_to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let enlarged = cx
            .debug_bounds("note-window")
            .expect("enlarged note-window");
        assert!(
            f32::from(enlarged.size.width) >= NOTE_DEFAULT_WIDTH + 170.0
                && f32::from(enlarged.size.height) >= NOTE_DEFAULT_HEIGHT + 130.0,
            "note window must enlarge beyond default 380x340, got {:?}",
            enlarged.size
        );
        assert!(
            (f32::from(enlarged.origin.x) - f32::from(initial.origin.x)).abs() <= 1.5
                && (f32::from(enlarged.origin.y) - f32::from(initial.origin.y)).abs() <= 1.5,
            "top-left origin must stay pinned during resize"
        );

        // 2. Drag far past pane bottom-right -> clamped cleanly inside pane.
        let grip2 = cx.debug_bounds("note-resize-grip").unwrap().center();
        let huge_to = grip2 + point(px(2000.), px(2000.));
        cx.simulate_mouse_down(grip2, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(huge_to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(huge_to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let clamped_big = cx.debug_bounds("note-window").unwrap();
        let pane = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
        assert!(
            clamped_big.right() <= pane.right() - px(7.0)
                && clamped_big.bottom() <= pane.bottom() - px(7.0),
            "enlarged note window must stay inside pane: card={clamped_big:?} pane={pane:?}"
        );

        // 3. Drag far up-left -> clamped to minimum size.
        let grip3 = cx.debug_bounds("note-resize-grip").unwrap().center();
        let tiny_to = grip3 - point(px(1500.), px(1500.));
        cx.simulate_mouse_down(grip3, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(tiny_to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(tiny_to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let shrunk = cx.debug_bounds("note-window").unwrap();
        assert!(
            (f32::from(shrunk.size.width) - NOTE_MIN_WIDTH).abs() <= 1.5
                && (f32::from(shrunk.size.height) - NOTE_MIN_HEIGHT).abs() <= 1.5,
            "shrinking must clamp to minimum size, got {:?}",
            shrunk.size
        );

        let _ = fs::remove_dir_all(dir);
    }
}
