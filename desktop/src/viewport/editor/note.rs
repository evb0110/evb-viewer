//! A note window belongs to its draft. Its position is a fraction of the anchor page, so a
//! zoom, sidebar toggle or scroll carries the window without moving the annotation itself.
use super::{Editor, Settings, Theme, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    history::annotations::Kind,
    pilot_edit::{NoteDraft, kinds},
    ui::{self, tokens},
    viewport::comments::{display_timestamp_ms, time_label},
};
use gpui::{
    AnyElement, Bounds, BoxShadow, Context, CursorStyle, Focusable as _, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Role, SharedString,
    Size, Window, canvas, container_query, div, point, prelude::*, px, size, svg,
};

const NOTE_DEFAULT_WIDTH: f32 = 280.0;
const NOTE_DEFAULT_HEIGHT: f32 = 140.0;
const NOTE_MIN_WIDTH: f32 = 260.0;
const NOTE_MIN_HEIGHT: f32 = 140.0;
const NOTE_HEADER_ACTION_SIZE: f32 = 23.0;
const NOTE_TEXTAREA_FONT_SIZE: f32 = 16.32;
const NOTE_TEXTAREA_LINE_HEIGHT: f32 = 1.35 * NOTE_TEXTAREA_FONT_SIZE;

#[derive(Clone, Copy)]
struct ResizeGrab {
    origin: Point<Pixels>,
    start_pointer: Point<Pixels>,
    start_size: Size<Pixels>,
}

#[derive(Default)]
pub(super) struct Position {
    pub(super) anchor: Option<Point<f32>>,
    pub(super) size: Option<Size<Pixels>>,
    automatic: Option<Point<f32>>,
    hovered: bool,
    visible: bool,
    more: Option<gpui::FocusHandle>,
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

    fn opening_origin(self, marker: Point<Pixels>) -> Point<Pixels> {
        let pin_radius = px(tokens::NOTE_ANCHOR_SIZE * 0.5);
        let gap = px(12.);
        let clearance = pin_radius + px(8.);
        let blocked = Bounds::new(
            marker - point(clearance, clearance),
            size(clearance * 2., clearance * 2.),
        );
        let side_y = (marker.y - px(28.)).round();
        let vert_x = (marker.x - self.size.width * 0.5).round();
        // Place beside the marker in order: right, else left, else below, else above,
        // clamped inside the pane and never covering the marker.
        let candidates = [
            point((marker.x + pin_radius + gap).ceil(), side_y),
            point(
                (marker.x - pin_radius - gap - self.size.width).floor(),
                side_y,
            ),
            point(vert_x, (marker.y + pin_radius + gap).ceil()),
            point(
                vert_x,
                (marker.y - pin_radius - gap - self.size.height).floor(),
            ),
        ]
        .map(|candidate| self.clamp(candidate));
        candidates
            .into_iter()
            .find(|candidate| !Bounds::new(*candidate, self.size).intersects(&blocked))
            .unwrap_or(candidates[0])
    }

    fn anchor(self, origin: Point<Pixels>) -> Point<f32> {
        let offset = origin - self.page.origin;
        point(
            offset.x / self.page.size.width,
            offset.y / self.page.size.height,
        )
    }

    fn resolve(self, anchor: Point<f32>) -> Point<Pixels> {
        let origin = self.page.origin
            + point(
                self.page.size.width * anchor.x,
                self.page.size.height * anchor.y,
            );
        point(self.clamp(origin).x, origin.y.round())
    }

    fn held(&mut self, anchor: Point<f32>, reserved: &[Bounds<Pixels>]) -> Point<Pixels> {
        let at = self.resolve(anchor);
        let mut limit = self.page.bottom();
        for r in reserved {
            if r.top() > at.y && r.left() < at.x + self.size.width && r.right() > at.x {
                limit = limit.min(r.top());
            }
        }
        self.size.height = self
            .size
            .height
            .min((limit - at.y - px(8.)).max(px(NOTE_MIN_HEIGHT)));
        at
    }

    // Use page coordinates vertically so scrolling cannot repack the cards.
    fn place(
        mut self,
        marker: Point<Pixels>,
        occupied: &[Bounds<Pixels>],
        reserved: &[Bounds<Pixels>],
        neighbours: &[Bounds<Pixels>],
    ) -> Point<Pixels> {
        self.pane.origin.y = self.page.top();
        self.pane.size.height = self.page.size.height.max(self.size.height + px(16.));
        let fallback = self.opening_origin(marker);
        let gap = px(8.);
        let mut sides = [
            self.page.right() + gap,
            self.page.left() - gap - self.size.width,
        ];
        if marker.x < self.page.center().x {
            sides.swap(0, 1);
        }
        let blocked = Bounds::centered_at(marker, size(px(28.), px(28.)));
        let top = self.pane.top() + gap;
        let bottom = self.pane.bottom() - gap - self.size.height;
        // Prefer free margins, then the page. Relax automatic collisions before manual ones.
        for (occupied, margins) in [(occupied, true), (occupied, false), (reserved, false)] {
            for x in sides.into_iter().chain([
                fallback.x,
                self.pane.left() + gap,
                self.pane.right() - gap - self.size.width,
            ]) {
                if x < self.pane.left() + gap || x + self.size.width > self.pane.right() - gap {
                    continue;
                }
                if margins && !sides.contains(&x) {
                    continue;
                }
                let mut y = top;
                let mut closest = None;
                let mut distance = f32::INFINITY;
                let mut consider = |lo: Pixels, hi: Pixels| {
                    if lo > hi {
                        return;
                    }
                    let at = fallback.y.clamp(lo, hi);
                    let d = f32::from(at - fallback.y).abs();
                    if d < distance {
                        distance = d;
                        closest = Some(point(x, at))
                    }
                };
                for rect in occupied
                    .iter()
                    .filter(|r| r.left() < x + self.size.width + gap && r.right() + gap > x)
                {
                    consider(y, (rect.top() - self.size.height - gap).min(bottom));
                    y = y.max(rect.bottom() + gap);
                }
                consider(y, bottom);
                if let Some(at) = closest
                    && !Bounds::new(at, self.size).intersects(&blocked)
                    && (!margins
                        || !neighbours
                            .iter()
                            .any(|r| Bounds::new(at, self.size).intersects(r)))
                {
                    return at;
                }
            }
        }
        fallback
    }
}

fn connector_edge(rect: Bounds<Pixels>, target: Point<Pixels>) -> Point<Pixels> {
    let center = rect.center();
    let delta = target - center;
    let x = f32::from(delta.x).abs() / f32::from(rect.size.width);
    let y = f32::from(delta.y).abs() / f32::from(rect.size.height);
    center + delta * (0.5 / x.max(y).max(0.5))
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
        let draft = self.active()?;
        (draft.note.annotation().kind == Kind::Note).then_some(&draft.note)
    }

    /// The open comment attached to a text markup (`Kind::TextMarkup`).
    pub(in crate::viewport) fn markup_comment_draft(&self) -> Option<&NoteDraft> {
        let draft = self.active()?;
        draft.note.markup_comment().then_some(&draft.note)
    }
}

impl Viewer {
    /// Recolours a sticky note or the markup that owns an open comment.
    /// Returns whether the colour change was accepted. Each colour change on a saved note is
    /// its own Undo step and does not coalesce with text edits or earlier colour changes.
    pub(super) fn recolor_sticky_draft(&mut self, color: &str, cx: &mut Context<Self>) -> bool {
        if self.editor_busy(cx) || self.note_waits_for_pages(cx) {
            return false;
        }
        let Some(draft) = self.editor.active() else {
            return false;
        };
        let id = draft.note.id().to_owned();
        let read_only = crate::pilot_edit::locked(draft.note.annotation());
        if read_only {
            return false;
        }
        let existing = self
            .edit_snapshot()
            .filter(|(_, edits)| edits.get(&id).is_some());
        if let Some((_, mut edits)) = existing {
            match edits.recolor(&id, color) {
                Ok(true) => {
                    if let Some(draft) = self.editor.active_mut() {
                        draft.note.set_color(color);
                        draft.session_undo_key = None;
                    }
                    self.commit_edits(edits, cx);
                    self.sync_note(cx);
                    cx.notify();
                    true
                }
                Ok(false) => false,
                Err(error) => {
                    self.editor
                        .feedback_error("errors.annotation.updateNote", &error);
                    cx.notify();
                    false
                }
            }
        } else if let Some(draft) = self.editor.active_mut()
            && !draft.in_history
        {
            draft.note.set_color(color);
            self.sync_note(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Layout after the page canvas prepaints, with this very frame's placement.
    pub(in crate::viewport) fn note_window(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.editor.composing() {
            return None;
        }
        let view = cx.entity();
        Some(
            container_query(move |_, window, cx| {
                view.update(cx, |viewer, cx| {
                    let mut layer = div().absolute().inset_0().overflow_hidden();
                    layer = layer.children(viewer.inline_label(window, cx));
                    let active = viewer.editor.active;
                    let mut occupied = Vec::with_capacity(viewer.editor.cards.len());
                    let mut front = None;
                    let mut reserved = Vec::new();
                    for pass in 0..3 {
                        for index in 0..viewer.editor.cards.len() {
                            let d = &viewer.editor.cards[index];
                            let priority = if d.window.anchor.is_some() {
                                0
                            } else if d.window.automatic.is_some()
                                && d.field.focus_handle(cx).is_focused(window)
                            {
                                1
                            } else {
                                2
                            };
                            if !d.note.sticky_note() || priority != pass {
                                continue;
                            }
                            let top = Some(d.id()) == active;
                            let card =
                                viewer.floating_note(index, &mut occupied, &reserved, window, cx);
                            if top {
                                front = card
                            } else {
                                layer = layer.children(card)
                            }
                        }
                        if pass == 1 {
                            reserved.clone_from(&occupied);
                        }
                    }
                    layer = layer.children(front);
                    layer.into_any_element()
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
        self.editor.cards.iter().any(|draft| draft.note.id() == id)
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
        ui::note_tooltip_overlay(
            "note-marker-tooltip",
            label,
            marker_bounds,
            window.viewport_size().width,
            cx,
        )
    }

    pub(in crate::viewport) fn focused_note_visible(&self) -> bool {
        self.editor
            .active()
            .is_some_and(|d| !d.note.sticky_note() || d.window.visible)
    }

    pub(in crate::viewport) fn close_all_notes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() || !self.flush_cards(false, window, cx) {
            return;
        }
        self.editor.cards.retain(|d| !d.note.sticky_note());
        self.editor.active = self.editor.label().map(super::Draft::id);
        self.editor.select(None);
        self.sync_note(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::viewport) fn delete_note_from_menu(
        &mut self,
        field: gpui::EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(d) = self.editor.cards.iter().find(|d| d.id() == field) {
            window.focus(&d.field.focus_handle(cx), cx);
            self.editor.active = Some(field);
            self.delete_open_note(window, cx);
        }
    }

    pub(in crate::viewport) fn delete_open_note(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            return;
        }
        let Some(draft) = self.editor.active() else {
            return;
        };
        let comment = draft.note.markup_comment();
        let id = draft.note.id().to_owned();
        if !comment
            && let Some(error) = self
                .document
                .as_ref()
                .and_then(|doc| doc.edits.as_ref())
                .filter(|edits| edits.get(&id).is_some())
                .and_then(|edits| edits.check_delete(&id).err())
        {
            self.editor
                .feedback_error("errors.annotation.delete", &error);
            cx.notify();
            return;
        }
        if !self.flush_cards(false, window, cx) {
            return;
        }
        if comment {
            if let Some(draft) = self.editor.active_mut() {
                draft.session_undo_key = None;
            }
            self.finish_note(super::FinishNote::DeleteComment, window, cx);
            return;
        }
        if self.delete_annotations(&[id], cx) {
            if let Some(notice) = self.controls.undo_notice.as_mut() {
                notice.note = true;
            }
            self.cancel_note(window, cx);
        }
    }

    fn floating_note(
        &mut self,
        index: usize,
        occupied: &mut Vec<Bounds<Pixels>>,
        reserved: &[Bounds<Pixels>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let note_notice_key = match self
            .editor
            .feedback_state()
            .map(crate::shell::catalog::NoticeText::key)
        {
            Some(key @ ("noteWindow.writeNote" | "noteWindow.saving")) => Some(key),
            _ => None,
        };
        let several = self
            .editor
            .cards
            .iter()
            .filter(|d| d.note.sticky_note())
            .nth(1)
            .is_some();
        let draft = &mut self.editor.cards[index];
        draft.window.visible = false;
        let active = Some(draft.id()) == self.editor.active;
        let locked = crate::pilot_edit::locked(draft.note.annotation());
        let voice = if active && !locked {
            Voice::Status
        } else {
            Voice::Quiet
        };
        let note_notice_key = note_notice_key
            .filter(|_| active)
            .or(locked.then_some("errors.annotation.lockedNote"));
        let field_id = draft.id();
        if draft.blur.is_none() {
            let id = draft.note.id().to_owned();
            draft.blur =
                Some(
                    cx.on_focus(&draft.field.focus_handle(cx), window, move |v, _, cx| {
                        if v.editor.raise_card(&id) {
                            v.editor.select(Some(id.clone()));
                            cx.notify();
                        }
                    }),
                );
        }
        let doc = self.document.as_ref()?;
        let pane = self.page_hitbox.as_ref()?.bounds;
        let missing = draft.note.page() > doc.pages.len();
        let page = if missing {
            pane
        } else {
            doc.text.placement(draft.note.page())?.bounds
        };
        if !page.intersects(&pane) {
            return None;
        }
        let max_w = (pane.size.width - px(16.)).max(px(1.));
        let desired = draft.window.size.unwrap_or_else(|| {
            let width = NOTE_DEFAULT_WIDTH.min(f32::from(max_w));
            let lines = draft.field.update(cx, |f, _| {
                f.note_lines((width - 48.).max(1.), NOTE_TEXTAREA_FONT_SIZE, window)
            });
            let h = 78. + lines as f32 * NOTE_TEXTAREA_LINE_HEIGHT;
            size(px(width), px(h.ceil().clamp(NOTE_DEFAULT_HEIGHT, 360.)))
        });
        let max_h = (pane.size.height - px(16.)).max(px(1.));
        let min_w = px(NOTE_MIN_WIDTH).min(max_w);
        let min_h = px(NOTE_MIN_HEIGHT).min(max_h);
        let frame = Frame {
            page,
            pane,
            size: size(
                desired.width.min(max_w).max(min_w).round(),
                desired.height.min(max_h).max(min_h).round(),
            ),
        };
        let marker_center = if missing {
            pane.center()
        } else {
            let [a, _, c, _] = doc.note_marker_corners(&draft.note)?;
            a + (c - a) * 0.5
        };
        let focused = draft.field.focus_handle(cx).is_focused(window);
        let mut frame = frame;
        let origin = if let Some(a) = draft.window.anchor {
            frame.resolve(a)
        } else if focused && let Some(a) = draft.window.automatic {
            frame.held(a, occupied)
        } else {
            let neighbours: Vec<_> = doc
                .text
                .placed_pages()
                .filter(|n| *n != draft.note.page())
                .filter_map(|n| doc.text.placement(n).map(|p| p.bounds))
                .filter(|r| r.intersects(&pane))
                .collect();
            let at = frame.place(marker_center, occupied, reserved, &neighbours);
            draft.window.automatic = Some(frame.anchor(at));
            at
        };
        let card_bounds = Bounds::new(origin, frame.size);
        occupied.insert(
            occupied.partition_point(|r| r.top() < origin.y),
            card_bounds,
        );
        if !card_bounds.intersects(&pane) {
            return None;
        }
        draft.window.visible = true;
        let paired = focused
            || draft.window.hovered
            || self.editor.note_tooltip.hovered.as_deref() == Some(draft.note.id());
        let offset = origin - pane.origin;
        let moving = draft.window.grab.is_some();
        let resizing = draft.window.resize.is_some();

        let existing_note = doc
            .edits
            .as_ref()
            .is_some_and(|edits| edits.get(draft.note.id()).is_some());
        let is_new_sticky = draft.note.annotation().kind == Kind::Note && !existing_note;
        let can_delete_header = !locked
            && (existing_note
                || draft.note.markup_comment()
                || !draft.field.read(cx).text().trim().is_empty());

        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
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
        let empty = is_new_sticky && draft.field.read(cx).text().is_empty();
        let note_notice = note_notice_key
            .or(empty.then_some("noteWindow.emptyHint"))
            .map(|key| active.strings.text(key).to_owned());

        let strings = active.strings.clone();
        let field_w = (frame.size.width - px(48.)).max(px(1.));
        let header_est = 60.0;
        let notice_est = if note_notice.is_some() { 22.0 } else { 0.0 };
        let raw_field_h = (f32::from(frame.size.height) - header_est - notice_est - 16.)
            .max(NOTE_TEXTAREA_LINE_HEIGHT);
        let snapped_lines = (raw_field_h / NOTE_TEXTAREA_LINE_HEIGHT).floor().max(1.0);
        let field_h = snapped_lines * NOTE_TEXTAREA_LINE_HEIGHT;
        draft.field.update(cx, |field, _| {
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
        let resize_id = draft.note.id().to_owned();
        let minimize_id = resize_id.clone();
        let grab_id = resize_id.clone();
        let header_actions = div()
            .flex()
            .items_center()
            .gap(px(4.5))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(can_delete_header || several, |row| {
                row.child(div().debug_selector(|| "note-more".into()).child({
                    let label = strings.text("annotations.moreOptions").to_owned();
                    let close_all = strings.text("noteWindow.closeAll").to_owned();
                    let anchor = origin + point(frame.size.width - px(56.), px(32.));
                    let focus = draft
                        .window
                        .more
                        .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
                        .clone();
                    ui::IconButton::new("note-more", "ph:dots-three", label.clone())
                        .size(px(NOTE_HEADER_ACTION_SIZE))
                        .icon_size(px(tokens::ICON_SIZE_XS))
                        .radius(px(0.))
                        .focus_handle(focus)
                        .icon_color(note_theme.button_fg)
                        .bg(note_theme.button_bg)
                        .border_color(note_theme.button_border)
                        .states(note_theme.button_states)
                        .on_click(move |_, window, cx| {
                            delete_view.update(cx, |viewer, cx| {
                                use crate::viewport::controls::Choice;
                                let mut entries = Vec::new();
                                if can_delete_header {
                                    entries.push(
                                        ui::MenuItem::new(
                                            Choice::DeleteNote(field_id),
                                            delete_label.clone(),
                                        )
                                        .into(),
                                    );
                                }
                                if several {
                                    entries.push(
                                        ui::MenuItem::new(Choice::CloseAllNotes, close_all.clone())
                                            .disabled(viewer.editor.busy())
                                            .into(),
                                    );
                                }
                                viewer.open_menu(
                                    label.clone(),
                                    entries,
                                    ui::MenuAnchor::Point(anchor),
                                    tokens::CONTEXT_MENU_PREFERRED_WIDTH,
                                    window,
                                    cx,
                                );
                            });
                        })
                }))
            })
            .child(
                div().debug_selector(|| "note-minimize".into()).child(
                    ui::IconButton::new("note-minimize", "ph:minus", minimize_label)
                        .size(px(NOTE_HEADER_ACTION_SIZE))
                        .icon_size(px(tokens::ICON_SIZE_XS))
                        .radius(px(0.))
                        .icon_color(note_theme.button_fg)
                        .bg(note_theme.button_bg)
                        .border_color(note_theme.button_border)
                        .states(note_theme.button_states)
                        .hover_fg(note_theme.button_fg)
                        .on_click(move |_, window, cx| {
                            minimize_view.update(cx, |viewer, cx| {
                                if viewer.editor.raise_card(&minimize_id) {
                                    viewer.escape_note(window, cx);
                                }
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
            .px(px(8.))
            .pt(px(6.5))
            .pb(px(6.))
            .bg(note_theme.title_bg)
            .border_b_1()
            .border_color(note_theme.title_border)
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    if viewer.editor.raise_card(&grab_id)
                        && let Some(draft) = viewer.editor.active_mut()
                    {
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
                            .text_size(px(15.68))
                            .font_weight(FontWeight::BOLD)
                            .text_color(note_theme.text_heading)
                            .truncate()
                            .child(title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(14.08))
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
                            .text_size(px(13.76))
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
            .px(px(23.))
            .py(px(8.))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                crate::ui::focus_on_press(&field_focus, window, cx);
            })
            .relative()
            .when(empty, |slot| {
                slot.child(
                    div()
                        .absolute()
                        .left(px(26.))
                        .top(px(8.))
                        .debug_selector(|| "note-placeholder".into())
                        .text_color(note_theme.text_dim)
                        .child(strings.text("noteWindow.placeholder").to_owned()),
                )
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

        let corner = offset + point(frame.size.width, frame.size.height);
        let resize_grip = ui::handle::element(
            "note-resize-grip",
            corner,
            Point::default(),
            ui::handle::resize_cursor(1.0, 1.0),
            theme.primary,
        )
        .debug_selector(|| "note-resize-grip".into())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if viewer.editor.raise_card(&resize_id)
                    && let Some(draft) = viewer.editor.active_mut()
                {
                    draft.window.grab = None;
                    draft.window.resize = Some(ResizeGrab {
                        origin,
                        start_pointer: event.position,
                        start_size: frame.size,
                    });
                    cx.notify();
                }
            }),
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
            .on_hover(cx.listener(move |viewer, over: &bool, _, cx| {
                if let Some(d) = viewer.editor.cards.iter_mut().find(|d| d.id() == field_id) {
                    d.window.hovered = *over;
                    cx.notify();
                }
            }))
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
            .map(|el| match note_theme.card_outer_border {
                Some(outer) => el.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), outer).spread_radius(px(1.)),
                ]),
                None => el.shadow_lg(),
            })
            .bg(note_theme.bg)
            .border_1()
            .border_color(note_theme.border)
            .when(focused, |el| {
                el.border_2().border_color(note_theme.text_heading)
            })
            .when(!moving && !resizing, |s| s.occlude())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(field_slot)
            .when_some(note_notice, |el, message| {
                el.child(
                    div()
                        .id("note-window-status")
                        .debug_selector(|| "note-window-status".into())
                        .message(voice, message.clone())
                        .flex_none()
                        .px(px(10.))
                        .pb(px(4.))
                        .text_xs()
                        .text_color(note_theme.text_status)
                        .when(!empty, |el| el.truncate())
                        .child(message),
                )
            });

        let pin_size = tokens::NOTE_ANCHOR_SIZE;
        let pin_radius = pin_size * 0.5;
        let (connector, new_pin) = {
            let in_pane = pane.contains(&marker_center);
            let connector = (in_pane && paired)
                .then(|| {
                    let edge = connector_edge(card_bounds, marker_center);
                    let dx = f32::from(marker_center.x - edge.x);
                    let dy = f32::from(marker_center.y - edge.y);
                    let dist = (dx * dx + dy * dy).sqrt();
                    // Omit the connector when the note sits right beside its marker.
                    (dist - pin_radius > 24.0).then(|| {
                        let target = point(
                            marker_center.x - px(dx / dist * pin_radius),
                            marker_center.y - px(dy / dist * pin_radius),
                        );
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                paint_dashed_connector(window, edge, target, note_theme.pin_border);
                            },
                        )
                        .absolute()
                        .inset_0()
                    })
                })
                .flatten();
            let pin = ((is_new_sticky || paired) && in_pane).then(|| {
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
                    .border_color(note_theme.pin_selected_border)
                    .when(paired, |pin| {
                        pin.child(
                            div()
                                .absolute()
                                .inset(px(-4.))
                                .rounded_full()
                                .border_2()
                                .border_color(note_theme.pin_border)
                                .debug_selector(|| "note-pin-ring".into()),
                        )
                    })
                    .bg(note_theme.pin_selected_bg)
                    .opacity(0.92)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path("ph:chat-circle-text")
                            .size(px(10.))
                            .text_color(note_theme.pin_fg),
                    )
            });
            (connector, pin)
        };

        Some(
            div()
                .id(("note-card", field_id.as_u64()))
                .absolute()
                .inset_0()
                .when(moving || resizing, |overlay| {
                    overlay.occlude().child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                window.set_window_cursor_style(if resizing {
                                    ui::handle::resize_cursor(1.0, 1.0)
                                } else {
                                    CursorStyle::ClosedHand
                                });
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                })
                .on_mouse_move(cx.listener(move |viewer, event: &MouseMoveEvent, _, cx| {
                    viewer.drag_note_window(field_id, frame, event.position, event.dragging(), cx);
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.drag_note_window(field_id, frame, event.position, false, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |viewer, event: &MouseUpEvent, _, cx| {
                        viewer.drag_note_window(field_id, frame, event.position, false, cx);
                    }),
                )
                .children(connector)
                .children(new_pin)
                .child(note)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let end = bounds.bottom_right() - point(px(5.), px(5.));
                            for len in [px(6.), px(11.)] {
                                let mut path = PathBuilder::stroke(px(1.5));
                                path.add_polygon(
                                    &[end - point(len, px(0.)), end - point(px(0.), len)],
                                    false,
                                );
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, note_theme.text_dim)
                                }
                            }
                        },
                    )
                    .absolute()
                    .left(corner.x - px(18.))
                    .top(corner.y - px(18.))
                    .size(px(18.)),
                )
                .child(resize_grip)
                .into_any_element(),
        )
    }

    /// Lets go of a held note window. It stays where it is shown.
    pub(in crate::viewport) fn release_note_window(&mut self) {
        if let Some(draft) = self.editor.active_mut() {
            draft.window.grab = None;
            draft.window.resize = None;
        }
    }

    fn drag_note_window(
        &mut self,
        field_id: gpui::EntityId,
        frame: Frame,
        pointer: Point<Pixels>,
        held: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.editor.active_mut() else {
            return;
        };
        if draft.id() != field_id {
            return;
        }
        if let Some(grab) = draft.window.grab {
            let anchor = frame.anchor(frame.clamp(pointer - grab));
            draft.window.anchor = Some(anchor);
            let id = draft.note.id().to_owned();
            let size = draft.window.size;
            if !held {
                draft.window.grab = None;
            }
            self.editor.note_placements.insert(id, (anchor, size));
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
            let anchor = frame.anchor(resize.origin);
            let next_size = Some(size(next_w, next_h));
            draft.window.size = next_size;
            draft.window.anchor = Some(anchor);
            let id = draft.note.id().to_owned();
            if !held {
                draft.window.resize = None;
            }
            self.editor.note_placements.insert(id, (anchor, next_size));
            self.rested = false;
            cx.notify();
        }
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

    #[test]
    fn focus_stays_in_its_gap_while_typing() {
        let mut frame = Frame {
            pane: Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(500.))),
            page: Bounds::new(point(px(320.), px(0.)), size(px(640.), px(500.))),
            size: size(px(280.), px(140.)),
        };
        let first = Bounds::new(
            frame.place(point(px(860.), px(160.)), &[], &[], &[]),
            frame.size,
        );
        let marker = point(px(860.), px(400.));
        let initial = frame.place(marker, &[first], &[], &[]);
        frame.size.height = px(360.);
        let grown = frame.held(frame.anchor(initial), &[first]);
        assert_eq!(frame.size.height, px(140.));
        assert_eq!(grown, initial);
    }
    #[test]
    fn outside_margin_beats_facing_page() {
        let frame = Frame {
            pane: Bounds::new(point(px(0.), px(0.)), size(px(1570.), px(600.))),
            page: Bounds::new(point(px(320.), px(0.)), size(px(620.), px(600.))),
            size: size(px(280.), px(140.)),
        };
        let neighbour = Bounds::new(point(px(948.), px(0.)), frame.page.size);
        let marker = point(px(860.), px(160.));
        let at = frame.place(marker, &[], &[], &[neighbour]);
        assert!(!Bounds::new(at, frame.size).intersects(&neighbour));
        assert!(at.x + frame.size.width <= frame.page.left());
    }

    #[test]
    fn crowded_notes_use_both_margins_and_follow_their_page() {
        let mut frame = Frame {
            page: Bounds::new(point(px(320.), px(90.)), size(px(640.), px(700.))),
            pane: Bounds::new(point(px(0.), px(80.)), size(px(1280.), px(800.))),
            size: size(px(280.), px(140.)),
        };
        let pack = |frame: Frame| {
            let marker = frame.page.center();
            let mut cards = Vec::new();
            for _ in 0..8 {
                let at = frame.place(marker, &cards, &[], &[]);
                let card = Bounds::new(at, frame.size);
                assert!(!card.intersects(&frame.page), "{card:?}");
                assert!(cards.iter().all(|other| !other.intersects(&card)));
                cards.insert(cards.partition_point(|r| r.top() < at.y), card);
            }
            cards
        };
        let before = pack(frame);
        frame.page.origin.y -= px(240.);
        for (old, new) in before.iter().zip(pack(frame)) {
            assert_eq!(old.origin - point(px(0.), px(240.)), new.origin);
        }
    }

    #[gpui::test]
    fn typing_grows_a_card_until_the_field_scrolls_and_hover_pairs_its_marker(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("note-grow", cx);
        cx.simulate_resize(size(px(1450.), px(990.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                v.tab.sidebar = None;
                let page = v.document.as_ref().unwrap().pages[0];
                v.open_draft(
                    NoteDraft::sticky(0, page, [120., 620.], "#f59e0b"),
                    window,
                    cx,
                );
            });
        });
        let card = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.debug_bounds("note-window").unwrap()
        };
        let first = card(cx);
        assert_eq!(first.size, size(px(280.), px(140.)));
        cx.simulate_input(&"An observation on the upper shore. ".repeat(30));
        let long = card(cx);
        assert_eq!(long.size.height, px(360.));
        assert!(cx.debug_bounds("note-pin-ring").is_some());
        cx.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
        cx.update(|window, cx| window.focus(&view.read(cx).focus.clone(), cx));
        card(cx);
        assert!(cx.debug_bounds("note-pin-ring").is_none());
        cx.simulate_mouse_move(long.center(), None, Modifiers::none());
        card(cx);
        assert!(cx.debug_bounds("note-pin-ring").is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_position_keeps_each_corner_marker_visible() {
        let pane = Bounds::new(point(px(0.), px(83.)), size(px(1000.), px(650.)));
        let frame = Frame {
            page: pane,
            pane,
            size: size(px(NOTE_DEFAULT_WIDTH), px(NOTE_DEFAULT_HEIGHT)),
        };
        for marker in [
            point(px(22.), px(112.)),
            point(px(978.), px(112.)),
            point(px(22.), px(710.)),
            point(px(978.), px(710.)),
        ] {
            let origin = frame.opening_origin(marker);
            let card = Bounds::new(origin, frame.size);
            assert!(pane.contains(&origin) && pane.contains(&card.bottom_right()));
            let r = px(tokens::NOTE_ANCHOR_SIZE * 0.5);
            let pin = Bounds::new(marker - point(r, r), size(r * 2., r * 2.));
            assert!(!card.intersects(&pin), "{card:?} covers marker {pin:?}");
        }
    }

    #[gpui::test]
    fn sticky_note_header_actions_fit_inside_short_russian_markup_card(
        cx: &mut gpui::TestAppContext,
    ) {
        // Short window with Russian labels, status notice, and a markup comment.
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
                viewer.open_draft(Ok(draft), window, cx);
                viewer.editor.feedback_key("noteWindow.writeNote");
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        for (language, dark, scale) in [
            ("ru", false, 1.),
            ("de", false, 1.5),
            ("ru", true, 1.5),
            ("de", true, 1.),
        ] {
            cx.update(|window, cx| {
                let settings = &mut cx.global_mut::<Settings>().active;
                settings.strings = catalog::Strings::new(catalog::language(language));
                settings.dark = dark;
                settings.set_scale_override_for_test(Some(scale));
                window.refresh();
                window.draw(cx).clear(cx);
            });
            let card = cx.debug_bounds("note-window").expect("note-window bounds");
            for name in ["note-more", "note-minimize"] {
                let bounds = cx.debug_bounds(name).expect("header button bounds");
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
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn escape_away_from_the_open_page_keeps_its_draft(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("note-escape-page", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                let page = v.document.as_ref().unwrap().pages[0];
                v.open_draft(
                    NoteDraft::sticky(0, page, [120., 620.], "#f59e0b"),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.simulate_input("Still here");
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.jump(4);
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("note-window").is_none());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.jump(1);
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("note-window").is_some());
        assert_eq!(
            cx.read(|cx| view.read(cx).editor.note_draft(cx).unwrap().text),
            "Still here"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn note_menu_closes_both_cards_and_keeps_typed_text(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("notes-menu-all", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                let page = v.document.as_ref().unwrap().pages[0];
                for x in [100., 420.] {
                    v.open_draft(NoteDraft::sticky(0, page, [x, 600.], "#f59e0b"), window, cx);
                }
            });
        });
        cx.run_until_parked();
        cx.simulate_input("Keep this");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("note-more").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            assert!(!v.editor.composing());
            let edits = v.edit_snapshot().unwrap().1;
            assert_eq!(
                edits
                    .live()
                    .map(|e| e.fields["contents"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["Keep this"]
            );
        });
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
                viewer.open_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            let draft = viewer.editor.active().unwrap();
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
            assert!(!tree.contains("note-more"));
            assert!(tree.contains("note-minimize"));
        });
        assert!(cx.debug_bounds("note-placeholder").is_some());
        assert!(cx.debug_bounds("note-window-status").is_some());
        // Escape sent outside the editor must not discard the empty card.
        cx.update(|window, cx| window.focus(&view.read(cx).focus.clone(), cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let placeholder = cx.debug_bounds("note-placeholder").unwrap().center();
        cx.simulate_click(placeholder, Modifiers::none());
        // Type text and click Minimize: Escape rule commits changed text.
        cx.simulate_input("Keep on minimize");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("note-placeholder").is_none());
        assert!(cx.debug_bounds("note-window-status").is_none());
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
        // 2. Reopen existing note: deletion requires choosing a menu item.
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
                viewer.open_draft(Ok(draft), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let del_btn = cx
            .debug_bounds("note-more")
            .expect("existing note must show note menu")
            .center();
        cx.simulate_click(del_btn, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).editor.composing()));
        cx.simulate_keystrokes("down enter");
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

    /// No draft is written while a page operation runs, so a note or label opened then takes nothing that
    /// a crash could lose.
    #[gpui::test]
    fn a_note_begun_during_a_page_operation_waits_for_its_end(cx: &mut gpui::TestAppContext) {
        use crate::viewport::editor::Tool;
        for tool in [Tool::Note, Tool::Text] {
            let (dir, view, cx) = editable_tab(&format!("note-during-pages-{tool:?}"), cx);
            let set_paging = |paging: bool, cx: &mut VisualTestContext| {
                cx.update(|_, cx| {
                    let shared = view.read(cx).shared().unwrap().clone();
                    shared.update(cx, |document, cx| {
                        document.paging = paging;
                        document.edits.as_mut().unwrap().set_paging(paging);
                        cx.notify();
                    });
                });
                cx.run_until_parked();
            };
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(tool, cx)));
            cx.run_until_parked();
            let at = cx.read(|cx| {
                let document = view.read(cx).document.as_ref().unwrap();
                let page = document.text.placement(1).unwrap().bounds;
                page.origin + gpui::point(page.size.width * 0.2, page.size.height * 0.15)
            });
            set_paging(true, cx);
            cx.simulate_click(at, Modifiers::none());
            cx.simulate_input("Lost in a crash");
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.pick_color("#ef4444", cx)));
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                let note = viewer.note_draft(cx).expect("the card is open");
                assert_eq!(note.text, "", "{tool:?}");
                assert_ne!(viewer.current_color(cx), Some("#ef4444"), "{tool:?}");
                assert!(!viewer.has_unsaved_note(cx), "{tool:?}");
            });
            set_paging(false, cx);
            cx.simulate_input("Kept");
            cx.run_until_parked();
            cx.read(|cx| {
                let note = view.read(cx).note_draft(cx).unwrap();
                assert_eq!(note.text, "Kept", "{tool:?}");
            });
            let _ = fs::remove_dir_all(dir);
        }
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
                viewer.open_draft(draft, window, cx);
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
                viewer.open_draft(Ok(NoteDraft::editing(&saved).unwrap()), window, cx);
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
                viewer.open_draft(Ok(NoteDraft::editing(&ro).unwrap()), window, cx);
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
    fn note_marker_click_shift_click_drag_and_keyboard_work_in_hand_and_select_modes(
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

        // New notes expose the same minimize action as existing notes.
        let new_tree = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let placed = NoteDraft::sticky(0, page, [120., 660.], "#f59e0b");
                viewer.open_draft(placed, window, cx);
            });
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        let new_card = note_window_json(&new_tree);
        assert!(
            new_tree.contains("\"Minimize note\"")
                && !new_card.contains("\"Add note\"")
                && !new_card.contains("\"Save\"")
                && !new_card.contains("\"Cancel\""),
            "new note card must offer minimize without a footer: {new_card}"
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
                cx.read(|cx| view.read(cx).page_cursor_at(pin, cx)),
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

            // 2. Space on selected note marker opens it without an explicit save button.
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
                existing_tree.contains("\"Minimize note\"")
                    && !existing_card.contains("\"Save\"")
                    && !existing_card.contains("\"Add note\"")
                    && !existing_card.contains("\"Cancel\""),
                "existing note card must offer minimize without a footer: {existing_card}"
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
            assert_eq!(v.editor.snapshots(cx).count(), 2);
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
                cx.read(|cx| view.read(cx).page_cursor_at(pt, cx)),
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
    fn sticky_note_drag_owns_the_cursor_over_the_toolbar_until_release(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("note-drag-cursor", cx);
        cx.simulate_resize(size(px(1200.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [80., 680.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
        });
        let cursor = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| cx.debug_state()["windows"][0]["cursor_style"].clone())
        };
        cursor(cx);
        let toolbar = cx.debug_bounds("reader-toolbar").unwrap();
        let over = point(toolbar.left() + px(100.), toolbar.center().y);
        let idle = {
            cx.simulate_mouse_move(over, None, Modifiers::none());
            cursor(cx)
        };
        for expected in ["ResizeUpLeftDownRight", "ClosedHand"] {
            let from = if expected == "ClosedHand" {
                let card = cx.debug_bounds("note-window").unwrap();
                point(card.left() + px(12.), card.top() + px(12.))
            } else {
                cx.debug_bounds("note-resize-grip").unwrap().center()
            };
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::none());
            assert_eq!(cursor(cx), expected);
            cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
            assert_eq!(cursor(cx), idle);
        }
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
                viewer.open_draft(draft, window, cx);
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
            "note window must enlarge beyond its default size, got {:?}",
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

        // 4. A grip held while the window loses activation is let go: the box stays as shown.
        let grip4 = cx.debug_bounds("note-resize-grip").unwrap().center();
        let held_to = grip4 + point(px(60.), px(40.));
        cx.simulate_mouse_down(grip4, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(held_to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let held = cx.debug_bounds("note-window").unwrap();
        assert!(held.size.width > shrunk.size.width);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.simulate_mouse_move(held_to + point(px(90.), px(90.)), None, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("note-window").unwrap(), held);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_origin_places_note_beside_marker_right_left_below_above_and_never_covers_marker() {
        let pane = Bounds::new(point(px(0.), px(80.)), size(px(1200.), px(720.)));
        let frame = Frame {
            page: pane,
            pane,
            size: size(px(NOTE_DEFAULT_WIDTH), px(NOTE_DEFAULT_HEIGHT)),
        };
        let pin_r = px(tokens::NOTE_ANCHOR_SIZE * 0.5);

        // 1. Center marker -> opens immediately to the RIGHT of the marker (never far left).
        let center = point(px(500.), px(350.));
        let right = frame.opening_origin(center);
        assert!(
            right.x >= center.x + pin_r && right.x <= center.x + pin_r + px(24.),
            "center marker should open to its right: {right:?}"
        );

        // 2. Right-edge marker -> opens to the LEFT of the marker.
        let near_right = point(px(1050.), px(350.));
        let left = frame.opening_origin(near_right);
        assert!(
            left.x + frame.size.width <= near_right.x - pin_r,
            "right-edge marker should open to its left: {left:?}"
        );

        // 3. Narrow pane (no room left or right) -> opens BELOW when marker is near top.
        let narrow = Bounds::new(point(px(0.), px(80.)), size(px(440.), px(720.)));
        let narrow_frame = Frame {
            page: narrow,
            pane: narrow,
            size: size(px(NOTE_DEFAULT_WIDTH), px(NOTE_DEFAULT_HEIGHT)),
        };
        let top_mid = point(px(220.), px(140.));
        let below = narrow_frame.opening_origin(top_mid);
        assert!(
            below.y >= top_mid.y + pin_r,
            "narrow pane top marker should open below: {below:?}"
        );

        // 4. Narrow pane with marker near bottom -> opens ABOVE.
        let bottom_mid = point(px(220.), px(720.));
        let above = narrow_frame.opening_origin(bottom_mid);
        assert!(
            above.y + narrow_frame.size.height <= bottom_mid.y - pin_r,
            "narrow pane bottom marker should open above: {above:?}"
        );
    }

    #[gpui::test]
    fn open_sticky_note_blocks_nothing_selects_new_note_and_clears_selection_on_close(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            shell::{catalog::Command, commands::Action},
            viewport::{context_menu::CanvasChoice, styles::Target, tab::Panel},
        };

        let (dir, view, cx) = editable_tab("note-n7-flow", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                let page = viewer.document.as_ref().unwrap().pages[0];
                let first = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(first, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_input("First note");
        cx.run_until_parked();

        // While note #1 is open, tools/menus/page commands stay enabled (not blocked).
        let first_id = cx.update(|window, cx| {
            let viewer = view.read(cx);
            let focus = viewer.focus_state(window, cx);
            for action in [
                Action::Reader(Command::QuickNote),
                Action::Reader(Command::Save),
                Action::Reader(Command::SaveAs),
                Action::Image,
                Action::PasteImage,
                Action::Draw,
                Action::Highlight,
                Action::RotatePagesClockwise,
                Action::DeletePages,
                Action::Reader(Command::Crop),
            ] {
                assert!(
                    action.state(focus).enabled,
                    "open sticky note must not disable {action:?}"
                );
            }
            assert!(!viewer.editor.busy(), "an open note is not a running job");
            let id = viewer.editor.sticky_draft().unwrap().id().to_owned();
            assert_eq!(viewer.editor.selected, vec![id.clone()]);
            id
        });

        // Add a second note via context-menu AddNoteHere while note #1 is open:
        // commits note #1 first, opens note #2, and selects note #2 (NOT note #1!).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.run_canvas_choice(
                    CanvasChoice::AddNoteHere {
                        page: 1,
                        page_point: [320., 520.],
                        generation,
                    },
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_input("Second note");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let second_id = cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get(&first_id).unwrap().fields["contents"],
                "First note"
            );
            let id = viewer.editor.sticky_draft().unwrap().id().to_owned();
            assert_ne!(id, first_id);
            assert_eq!(
                viewer.editor.selected,
                vec![id.clone()],
                "new note must be selected instead of the first note"
            );
            let controls = viewer.style_controls(cx).unwrap();
            assert_eq!(controls.target, Target::Selected);
            id
        });

        // Closing the new note commits it and leaves nothing selected.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.escape_note(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.note_draft(cx).is_none());
            assert!(viewer.editor.snapshots(cx).any(|n| n.id() == first_id));
            assert!(
                viewer.editor.selected.is_empty(),
                "closing a note must leave nothing selected that the user did not select"
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get(&second_id).unwrap().fields["contents"],
                "Second note"
            );
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn moving_pages_first_writes_the_open_note_to_its_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("note-page-move", cx);
        let id = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                let id = draft.as_ref().unwrap().id().to_owned();
                viewer.open_draft(draft, window, cx);
                id
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_input("On page one");
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let targets = viewer.page_targets_at(0);
                let generation = targets.generation;
                let turn = crate::pilot_edit::PageOp::Rotate {
                    pages: vec![0],
                    angle: 90,
                };
                viewer.run_page_op(turn, generation, cx);
                assert!(viewer.editor.composing(), "a late page change waits");
                viewer.drop_pages(targets, 2, window, cx);
                assert!(viewer.editor.composing());
                let edits = viewer.edit_snapshot().unwrap().1;
                assert_eq!(edits.get(&id).unwrap().fields["contents"], "On page one");
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn dragged_note_position_is_kept_across_close_and_reopen(cx: &mut gpui::TestAppContext) {
        use gpui::MouseButton;

        let (dir, view, cx) = editable_tab("note-keep-drag", cx);
        cx.simulate_resize(size(px(1200.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.tab.sidebar = None;
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft = NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_input("Dragged note");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let before = cx.debug_bounds("note-window").unwrap();
        let grab = point(before.left() + px(24.), before.top() + px(14.));
        let to = grab + point(px(140.), px(-90.));
        cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dragged = cx.debug_bounds("note-window").unwrap();
        assert!(
            (f32::from(dragged.origin.x - before.origin.x) - 140.0).abs() <= 4.0
                && (f32::from(dragged.origin.y - before.origin.y) + 90.0).abs() <= 4.0,
            "drag should move the note window: before={before:?} dragged={dragged:?}"
        );

        // Close and reopen the note -> dragged position must be preserved.
        let note_id = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let id = viewer.editor.sticky_draft().unwrap().id().to_owned();
                viewer.escape_note(window, cx);
                id
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let entity = viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(&note_id)
                    .unwrap()
                    .clone();
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let reopened = cx.debug_bounds("note-window").unwrap();
        assert!(
            (f32::from(reopened.origin.x - dragged.origin.x)).abs() <= 2.0
                && (f32::from(reopened.origin.y - dragged.origin.y)).abs() <= 2.0,
            "reopened note must keep its dragged position: dragged={dragged:?} reopened={reopened:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn recoloring_open_sticky_note_gives_one_undo_step_per_colour_apart_from_text(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };

        let (dir, view, cx) = editable_tab("note-recolor-undo", cx);
        let note_id = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.set_fake_publish_for_test();
                let id = edits
                    .create(
                        Kind::Note,
                        0,
                        serde_json::json!({
                            "position": { "left": 0.2, "top": 0.2, "width": 0.04, "height": 0.04 },
                            "contents": "Initial",
                            "color": "#f59e0b",
                        }),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                let entity = viewer.edit_snapshot().unwrap().1.get(&id).unwrap().clone();
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                id
            })
        });
        cx.run_until_parked();

        let state = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let viewer = view.read(cx);
                let entity = viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(&note_id)
                    .unwrap()
                    .clone();
                let color = entity.fields["color"].as_str().unwrap().to_owned();
                let contents = entity.fields["contents"].as_str().unwrap().to_owned();
                let draft_color = viewer
                    .editor
                    .sticky_draft()
                    .and_then(|d| d.annotation().fields["color"].as_str().map(str::to_owned));
                (color, contents, draft_color)
            })
        };

        // 1. Two consecutive colour changes on an open note produce two separate Undo steps.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.pick_color("#22c55e", cx));
                assert!(viewer.pick_color("#3b82f6", cx));
            });
        });
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#3b82f6".into(), "Initial".into(), Some("#3b82f6".into()))
        );

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#22c55e".into(), "Initial".into(), Some("#22c55e".into())),
            "first Undo must step back only the second colour change"
        );

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#f59e0b".into(), "Initial".into(), Some("#f59e0b".into())),
            "second Undo must return to the original colour"
        );

        // 2. Colour change followed by typing and closing keeps text and colour in separate Undo steps.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.pick_color("#22c55e", cx));
                let field = viewer.editor.active().unwrap().field.clone();
                field.update(cx, |f, cx| f.set_text("Initial + more", window, cx));
                viewer.escape_note(window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(state(cx), ("#22c55e".into(), "Initial + more".into(), None));

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#22c55e".into(), "Initial".into(), None),
            "Undo after closing must revert typed text without undoing the colour change"
        );

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#f59e0b".into(), "Initial".into(), None),
            "next Undo must revert the colour change"
        );

        // 3. Committed text edit (populating session_undo_key) followed by colour change stays separate.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let entity = viewer
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(&note_id)
                    .unwrap()
                    .clone();
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                let field = viewer.editor.active().unwrap().field.clone();
                field.update(cx, |f, cx| f.set_text("Saved text", window, cx));
                viewer.run_action(Action::Reader(Command::Save), Origin::Keyboard, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                assert!(
                    viewer.editor.active().unwrap().session_undo_key.is_some(),
                    "Save on open note should establish a text session_undo_key"
                );
                assert!(viewer.pick_color("#3b82f6", cx));
                assert_eq!(
                    viewer.editor.active().unwrap().session_undo_key,
                    None,
                    "recolouring must break the text session_undo_key"
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            (
                "#3b82f6".into(),
                "Saved text".into(),
                Some("#3b82f6".into())
            )
        );

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            (
                "#f59e0b".into(),
                "Saved text".into(),
                Some("#f59e0b".into())
            ),
            "Undo must revert only the colour change and keep the saved text edit"
        );

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            ("#f59e0b".into(), "Initial".into(), Some("#f59e0b".into())),
            "second Undo must revert the text edit"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delete_open_note_with_locked_reply_keeps_draft_and_explains(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("note-locked-reply", cx);
        let note_id = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let mut edits = viewer.document.as_ref().unwrap().edits.clone().unwrap();
                let parent = crate::history::annotations::Entity {
                    kind: Kind::Note,
                    identity: crate::history::annotations::Identity {
                        id: "note-locked-reply".into(),
                        pdf_ref: Some("11R0".into()),
                    },
                    page_index: 0,
                    revision: 0,
                    persisted_revision: 0,
                    deleted: false,
                    author: None,
                    materialized: true,
                    image_data: None,
                    fields: serde_json::json!({
                        "contents": "Parent note",
                        "position": {"left": 0.2, "top": 0.2, "width": 0.05, "height": 0.05},
                        "color": "#f59e0b",
                        "replies": [{
                            "objectNumber": 12,
                            "generationNumber": 0,
                            "contents": "Locked reviewer reply",
                            "author": "Reviewer",
                            "createdAt": null,
                            "modifiedAt": null
                        }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                };
                let id = parent.identity.id.clone();
                edits.import(vec![parent], "rev-1").unwrap();
                edits
                    .set_locked_reply_refs(std::collections::BTreeSet::from(["11 0 R".to_owned()]));
                let entity = edits.get(&id).unwrap().clone();
                viewer.commit_edits(edits, cx);
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                id
            })
        });
        cx.run_until_parked();
        cx.simulate_input(" edited");
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.delete_open_note(window, cx);
                let draft = viewer
                    .editor
                    .active()
                    .expect("refused delete must keep the open note draft intact");
                assert!(
                    draft.field.read(cx).text().contains("edited"),
                    "refused delete must preserve unsaved edits in the note draft"
                );
                assert_eq!(
                    viewer
                        .editor
                        .feedback_state()
                        .map(crate::shell::catalog::NoticeText::key),
                    Some("errors.annotation.lockedReply")
                );
                let edits = viewer.edit_snapshot().unwrap().1;
                assert!(edits.get(&note_id).is_some());
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delete_annotation_action_while_composing_note_with_locked_reply_keeps_open_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("note-locked-reply-action", cx);
        let note_id = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let mut edits = viewer.document.as_ref().unwrap().edits.clone().unwrap();
                let parent = crate::history::annotations::Entity {
                    kind: Kind::Note,
                    identity: crate::history::annotations::Identity {
                        id: "note-locked-reply-action".into(),
                        pdf_ref: Some("11 0 R".into()),
                    },
                    page_index: 0,
                    revision: 0,
                    persisted_revision: 0,
                    deleted: false,
                    author: None,
                    materialized: true,
                    image_data: None,
                    fields: serde_json::json!({
                        "contents": "Parent note",
                        "position": {"left": 0.2, "top": 0.2, "width": 0.05, "height": 0.05},
                        "color": "#f59e0b",
                        "replies": [{
                            "objectNumber": 12,
                            "generationNumber": 0,
                            "contents": "Locked reviewer reply",
                            "author": "Reviewer",
                            "createdAt": null,
                            "modifiedAt": null
                        }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                };
                let id = parent.identity.id.clone();
                edits.import(vec![parent], "rev-1").unwrap();
                edits
                    .set_locked_reply_refs(std::collections::BTreeSet::from(["11 0 R".to_owned()]));
                let entity = edits.get(&id).unwrap().clone();
                viewer.commit_edits(edits, cx);
                viewer.editor.select(Some(id.clone()));
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                id
            })
        });
        cx.run_until_parked();
        cx.simulate_input(" unsaved draft");
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|d| d.id);
                viewer.dispatch(
                    crate::shell::commands::Action::DeleteAnnotation,
                    crate::shell::commands::Origin::Menu,
                    target,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let draft = viewer.editor.active().expect(
                "Action::DeleteAnnotation must keep open draft when locked reply refuses delete",
            );
            assert!(
                draft.field.read(cx).text().contains("unsaved draft"),
                "unsaved draft text must stay open and editable"
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            let entity = edits.get(&note_id).expect("parent note must remain");
            assert_eq!(
                entity.fields.get("contents").and_then(|v| v.as_str()),
                Some("Parent note"),
                "refused Action::DeleteAnnotation must not commit the half-typed draft"
            );
            assert_eq!(
                viewer
                    .editor
                    .feedback_state()
                    .map(crate::shell::catalog::NoticeText::key),
                Some("errors.annotation.lockedReply")
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn refused_trash_delete_on_incomplete_inventory_keeps_open_note_text_and_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let stream = concat!(
            "{\"format\":\"evb-pdf-annotation-parse\",\"schemaVersion\":1,\"unreadablePages\":[1]}\n",
            "{\"entries\":[{\"kind\":\"note\",\"objectNumber\":5,\"generationNumber\":0,\"name\":\"good-page-note\",\"pageIndex\":0,\"contents\":\"Readable note on page one\",\"position\":{\"left\":0.1,\"top\":0.2,\"width\":0.04,\"height\":0.04},\"color\":\"#ffeb3b\",\"open\":false}]}\n",
        );
        let (entities, inventory) = crate::pilot_edit::kinds::parse_bounded_stream(
            std::io::Cursor::new(stream.as_bytes()),
            2,
            crate::pilot_edit::MAX_ANNOTATION_RECORDS,
            &crate::jobs::Stop::default(),
        )
        .expect("partial stream must succeed when only page 2 is unreadable");
        assert!(!inventory.complete);

        let (dir, view, cx) = editable_tab("note-incomplete-delete", cx);
        let note_id = entities[0].identity.id.clone();
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(entities, "rev-partial").unwrap();
                edits.set_inventory(inventory);
                let entity = edits.get(&note_id).unwrap().clone();
                viewer.commit_edits(edits, cx);
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input(" plus unsaved draft");
        cx.run_until_parked();

        let expected_text = "Readable note on page one plus unsaved draft";
        let expected_caret = (9, 13);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let field = viewer.editor.active().unwrap().field.clone();
                field.update(cx, |field, cx| {
                    field.select_range_for_test(expected_caret.0, expected_caret.1, window, cx);
                });
                assert_eq!(field.read(cx).text(), expected_text);
                assert_eq!(field.read(cx).caret(), expected_caret);
            });
            window.draw(cx).clear(cx);
        });

        let trash = cx
            .debug_bounds("note-more")
            .expect("existing note must show note menu")
            .center();
        cx.simulate_click(trash, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).editor.composing()));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();

        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let draft = viewer
                .editor
                .active()
                .expect("refused trash delete must keep the note open");
            assert_eq!(
                draft.field.read(cx).text(),
                expected_text,
                "refused trash delete must keep typed text"
            );
            assert_eq!(
                draft.field.read(cx).caret(),
                expected_caret,
                "refused trash delete must keep selection and caret"
            );
            assert_eq!(
                viewer
                    .editor
                    .feedback_state()
                    .map(crate::shell::catalog::NoticeText::key),
                Some("annotations.incompleteThread")
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            let entity = edits.get(&note_id).expect("note must remain in history");
            assert_eq!(
                entity.fields.get("contents").and_then(|v| v.as_str()),
                Some("Readable note on page one"),
                "refused trash delete must not commit the half-typed draft"
            );
        });

        // Action::DeleteAnnotation while composing must also refuse without closing or committing.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|d| d.id);
                viewer.dispatch(
                    crate::shell::commands::Action::DeleteAnnotation,
                    crate::shell::commands::Origin::Menu,
                    target,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let draft = viewer
                .editor
                .active()
                .expect("refused Action::DeleteAnnotation must keep the note open");
            assert_eq!(draft.field.read(cx).text(), expected_text);
            assert_eq!(draft.field.read(cx).caret(), expected_caret);
            assert_eq!(
                viewer
                    .editor
                    .feedback_state()
                    .map(crate::shell::catalog::NoticeText::key),
                Some("annotations.incompleteThread")
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            let entity = edits.get(&note_id).expect("note must remain in history");
            assert_eq!(
                entity.fields.get("contents").and_then(|v| v.as_str()),
                Some("Readable note on page one")
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn allowed_trash_delete_of_open_note_deletes_and_single_undo_restores(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{StateSummary, test_support};

        let (dir, view, cx) = editable_tab("note-allowed-trash-undo", cx);
        let note_id = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let mut draft = NoteDraft::sticky(0, page, [200., 660.], "#f59e0b").unwrap();
                draft.text = "Original note".into();
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.accept_sticky(draft).unwrap();
                let entity = edits.live().find(|e| e.kind == Kind::Note).unwrap().clone();
                let id = entity.identity.id.clone();
                viewer.commit_edits(edits, cx);
                viewer.edit_draft(NoteDraft::editing(&entity).unwrap(), window, cx);
                id
            })
        });
        cx.run_until_parked();
        cx.simulate_input(" unsaved edit");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let trash = cx
            .debug_bounds("note-more")
            .expect("existing note must show note menu")
            .center();

        // During an update restart handover seal, clicking trash refuses commit and keeps the note open.
        cx.update(|_, cx| {
            test_support::install_mock(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });
        cx.simulate_click(trash, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).editor.composing()));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let draft = viewer
                .editor
                .active()
                .expect("sealed handover must keep the open note draft");
            assert_eq!(draft.field.read(cx).text(), "Original note unsaved edit");
            let edits = viewer.edit_snapshot().unwrap().1;
            assert!(
                edits.get(&note_id).is_some(),
                "sealed handover must not delete the note"
            );
        });

        // Once handover unseals, clicking trash deletes the note and one Undo brings it back.
        cx.update(|_, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
        });
        cx.simulate_click(trash, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).editor.composing()));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();

        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.editor.composing(),
                "allowed trash delete must close the note"
            );
            let edits = viewer.edit_snapshot().unwrap().1;
            assert!(
                edits.get(&note_id).is_none(),
                "allowed trash delete must remove the note"
            );
            assert!(edits.can_undo(), "deletion must be undoable");
        });

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
        cx.run_until_parked();

        cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.edit_snapshot().unwrap().1;
            let restored = edits
                .get(&note_id)
                .expect("one Undo must bring the deleted note back");
            assert_eq!(
                restored.fields.get("contents").and_then(|v| v.as_str()),
                Some("Original note unsaved edit")
            );
        });
        let _ = fs::remove_dir_all(dir);
    }
}
