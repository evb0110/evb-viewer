//! Annotations in the view (M17): selection, movement by pointer or arrow keys, Delete,
//! and the paint of what the engine does not draw yet. The engine paints saved annotations and FreeText
//! previews; every other pending annotation is painted here from its canonical geometry until a Save
//! writes its appearance, and the slice hides the saved object it replaces (see `PilotEdit::display`).
use super::{Document, Drag, Viewer};
use crate::{
    history::annotations::{Entity, Kind},
    layout::PageBox,
    pilot_edit::{
        AnnotationEdit, NoteDraft,
        geometry::{Rect, marker_point, pdf_point},
        kinds::{
            self,
            handles::{Frame, HANDLES, Handle},
        },
    },
    selection::layer::{LinkKey, Placement},
    shell::commands::Action,
};
use gpui::{
    Bounds, ContentMask, Context, CursorStyle, Hsla, PathBuilder, Pixels, Point, Window, hsla,
    point, px,
};
use serde_json::{Value, json};

mod eraser;
mod label_pictures;
mod multiply;
#[cfg(test)]
mod page_tests;
mod placement;
mod settling;
#[path = "../../../packages/contracts/text_markup_stroke.rs"]
mod strokes;
pub(super) use eraser::Eraser;
pub(super) use label_pictures::LabelPictures;
pub(super) use multiply::{Multiplied, PageMark};
pub(super) use settling::Settling;

/// A press that moves less is a click.
pub(super) const DRAG_START: f32 = 6.;
const CARRY_EDGE: f64 = 40.;
const CARRY_STEP: f64 = 6.;
const CARRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);

/// Scrolls the page under a carry held at the edge. Dropping it stops the timer.
struct CarryScroll {
    position: Point<Pixels>,
    shift: bool,
    _task: gpui::Task<()>,
}

fn carry_edge_delta(pointer: f64, start: f64, end: f64, page_start: f64, page_end: f64) -> f64 {
    let zone = CARRY_EDGE.min((end - start) * 0.5);
    if pointer < start + zone {
        -CARRY_STEP.min((start - page_start).max(0.))
    } else if pointer > end - zone {
        CARRY_STEP.min((page_end - end).max(0.))
    } else {
        0.
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Grip {
    Move,
    Resize(Handle),
    Rotate,
}

/// One pointer gesture on an annotation: where it started and where the pointer is, in marker space.
pub(super) struct Carry {
    pub id: String,
    pub page_index: u32,
    pub start: [f64; 2],
    pub last: [f64; 2],
    /// Keep the original press in window coordinates until the pointer
    /// moves six logical pixels. Scrolling the page is not a drag.
    press: Option<Point<Pixels>>,
    grip: Grip,
    /// The pointer for the whole gesture.
    cursor: CursorStyle,
    shift: bool,
    /// A field can have grown while typing. Drag its displayed box, not
    /// the older rectangle held by the document.
    inline: Option<Rect>,
    /// True when releasing before the drag threshold should open this note (`Kind::Note`).
    open_on_click: bool,
    /// False for read-only notes that open on click but cannot be dragged.
    movable: bool,
    /// Runs while the pointer rests near an edge the page continues behind.
    scroll: Option<CarryScroll>,
}

impl Carry {
    pub(super) fn label_box(
        &self,
        doc: &Document,
        entity: &Entity,
        text: &str,
        size: f64,
        window: &Window,
    ) -> Option<(Rect, f64)> {
        let placed = Placed::of(doc, entity)?;
        let mut frame = Frame::of(entity, placed.page)?;
        if let Some(rect) = self.inline {
            frame.rect = rect;
        }
        if self.press.is_some() || self.start == self.last {
            return Some((frame.rect, size));
        }
        let Grip::Resize(handle) = self.grip else {
            let (dx, dy) = kinds::clamp_delta(frame.visible(), self.offset());
            return Some((frame.rect.translated(dx, dy), size));
        };
        let limits = super::styles::TEXT_SIZE;
        Some(frame.resize_label(
            handle,
            self.offset(),
            size,
            (limits.min, limits.max),
            |width| {
                crate::field::Field::label_lines(window, text, width, size as f32 * placed.scale())
            },
        ))
    }

    fn selection_patch(
        &self,
        entity: &Entity,
        doc: &Document,
        window: &Window,
    ) -> Option<serde_json::Map<String, Value>> {
        if entity.kind != Kind::TextBox || !matches!(self.grip, Grip::Resize(_)) {
            return self.patch(entity, doc.pages[entity.page_index as usize]);
        }
        let size = entity.fields.get("fontSize")?.as_f64()?;
        let (rect, next) = self.label_box(
            doc,
            entity,
            entity.fields.get("text")?.as_str()?,
            size,
            window,
        )?;
        let mut patch = kinds::resized(entity, rect)?;
        if next != size {
            patch.insert("fontSize".into(), json!(next));
        }
        Some(patch)
    }

    /// The same preview is used for an existing selection and a new paste.
    fn patch(&self, entity: &Entity, page: PageBox) -> Option<serde_json::Map<String, Value>> {
        match self.grip {
            Grip::Resize(handle) => kinds::resized(
                entity,
                Frame::of(entity, page)?.resize(
                    handle,
                    self.offset(),
                    self.shift && entity.kind == Kind::PlacedImage,
                ),
            ),
            Grip::Rotate => Frame::of(entity, page)?.turn_drag(self.start, self.last, self.shift),
            Grip::Move => {
                let (dx, dy) = self.offset();
                kinds::translated(entity, dx, dy)
            }
        }
    }

    fn offset(&self) -> (f64, f64) {
        (self.last[0] - self.start[0], self.last[1] - self.start[1])
    }
}

/// An arrow key moves the selection by a point of the page, Shift by ten.
fn nudge(page: PageBox, key: &str, shift: bool) -> Option<(f64, f64)> {
    let step = if shift { 10. } else { 1. };
    let [l, b, r, t] = page.view_box;
    let (w, h) = match page.rotation {
        90 | 270 => (t - b, r - l),
        _ => (r - l, t - b),
    };
    let (w, h) = (w * page.user_unit, h * page.user_unit);
    match key {
        "left" => Some((-step / w, 0.)),
        "right" => Some((step / w, 0.)),
        "up" => Some((0., -step / h)),
        "down" => Some((0., step / h)),
        _ => None,
    }
}

impl Document {
    pub(super) fn label_scale(&self, note: &NoteDraft) -> Option<f32> {
        Some(Placed::of(self, note.annotation())?.scale())
    }

    pub(super) fn label_handles(
        &self,
        note: &NoteDraft,
        rect: Rect,
    ) -> Option<(gpui::Bounds<Pixels>, [Point<Pixels>; 8])> {
        let placed = Placed::of(self, note.annotation())?;
        let mut frame = Frame::of(note.annotation(), placed.page)?;
        frame.rect = rect;
        let grips = HANDLES.map(|handle| placed.window(frame.at(handle)));
        Some((placement::enclosing([0, 2, 4, 6].map(|i| grips[i])), grips))
    }

    /// The top right of the annotation as painted, including the view rotation.
    #[cfg(test)]
    pub(super) fn note_anchor(&self, draft: &NoteDraft) -> Option<Point<Pixels>> {
        self.note_marker_corners(draft, None)?
            .into_iter()
            .reduce(|a, b| point(a.x.max(b.x), a.y.min(b.y)))
    }

    /// The four corners of the note's page marker in window pixels, including view rotation.
    pub(super) fn note_marker_corners(
        &self,
        draft: &NoteDraft,
        carry: Option<&Carry>,
    ) -> Option<[Point<Pixels>; 4]> {
        let placed = Placed {
            placement: self.text.placement(draft.page())?,
            page: *self.pages.get(draft.page() - 1)?,
        };
        let mut rect = draft.marker()?;
        if let Some(carry) = carry.filter(|c| c.id == draft.id()) {
            let (dx, dy) = carry.offset();
            rect = rect.translated(dx, dy);
        }
        Some(placed.corners(rect))
    }

    /// Four logical pixels at the current zoom, in fractions of the page.
    pub(super) fn annotation_slop(&self, page: usize) -> f64 {
        self.text.placement(page).map_or(0., |placement| {
            4. / f64::from(f32::from(placement.bounds.size.width)).max(1.)
        })
    }

    /// Screen-space center of a sticky note's circular pin, matching `paint_entity` and `floating_note`.
    pub(super) fn note_pin_center(&self, entity: &Entity) -> Option<Point<Pixels>> {
        if entity.kind != Kind::Note {
            return None;
        }
        let placed = Placed::of(self, entity)?;
        let position = rect_field(entity, "position")?;
        let corners = placed.corners(position);
        let (mut cx_sum, mut cy_sum) = (0.0_f32, 0.0_f32);
        for corner in corners {
            cx_sum += f32::from(corner.x);
            cy_sum += f32::from(corner.y);
        }
        Some(point(px(cx_sum * 0.25), px(cy_sum * 0.25)))
    }

    pub(super) fn hits_pin(&self, entity: &Entity, position: Point<Pixels>) -> bool {
        self.note_pin_center(entity).is_some_and(|center| {
            distance(position, center) <= crate::ui::tokens::NOTE_ANCHOR_SIZE * 0.5
        })
    }

    /// Topmost live sticky-note marker (`Kind::Note`) under a window pixel position,
    /// using the fixed screen-size circular pin so hit testing stays constant across zooms.
    pub(super) fn note_entity_at(&self, position: Point<Pixels>) -> Option<&Entity> {
        let edits = self.edits.as_ref()?;
        let (page_index, _) = self.marker_at(position)?;
        edits
            .on_page(page_index)
            .filter(|entity| self.hits_pin(entity, position))
            .last()
    }

    /// Topmost live annotation under a window pixel position, covering the fixed screen-size
    /// sticky-note pin across every zoom level.
    #[cfg(test)]
    pub(super) fn entity_at(&self, position: Point<Pixels>) -> Option<&Entity> {
        self.entity_at_with_selection(position, &[])
    }

    /// Topmost live annotation under a window pixel position. The frames of a selected group come
    /// first, so a press anywhere in one takes the group. Otherwise it accounts for which shapes
    /// are currently selected (unselected unfilled rectangles/circles and all lines/strokes
    /// only match on their stroke, leaving empty interiors open for text selection).
    pub(super) fn entity_at_with_selection(
        &self,
        position: Point<Pixels>,
        selected: &[String],
    ) -> Option<&Entity> {
        let edits = self.edits.as_ref()?;
        let (page_index, at) = self.marker_at(position)?;
        let page = self.pages[page_index as usize];
        let placement = self.text.placement(page_index as usize + 1)?;
        let placed = Placed { placement, page };
        let slop = self.annotation_slop(page_index as usize + 1);
        let in_frame =
            |entity: &Entity| Frame::of(entity, page).is_some_and(|frame| frame.contains(at, slop));
        if selected.len() > 1
            && let Some(member) = edits.on_page(page_index).find(|entity| {
                entity.kind == Kind::Shape
                    && selected.contains(&entity.identity.id)
                    && in_frame(entity)
            })
        {
            return Some(member);
        }
        edits
            .on_page(page_index)
            .filter(|entity| match entity.kind {
                Kind::Note => self.hits_pin(entity, position),
                Kind::TextMarkup => {
                    serde_json::from_value::<Vec<Rect>>(entity.fields["quadPoints"].clone())
                        .is_ok_and(|lines| lines.iter().any(|line| line.contains(at)))
                }
                Kind::Shape => placed.hits_shape(
                    entity,
                    position,
                    at,
                    selected.iter().any(|id| id == &entity.identity.id),
                ),
                _ => in_frame(entity),
            })
            .last()
    }

    /// The page and marker point under a window position.
    pub(super) fn marker_at(&self, position: Point<Pixels>) -> Option<(u32, [f64; 2])> {
        let (number, pdf) = self.text.pdf_point(position)?;
        let page = *self.pages.get(number - 1)?;
        Some((number as u32 - 1, marker_point(page, pdf)))
    }
}

impl Viewer {
    pub(super) fn select_all_annotations(&mut self, cx: &mut Context<Self>) -> bool {
        if self.editor.selected.is_empty() || self.editor.busy() {
            return false;
        }
        let Some(doc) = &mut self.document else {
            return false;
        };
        let Some(edits) = &doc.edits else {
            return false;
        };
        self.editor.selected = edits
            .live()
            .filter(|entity| entity.fields.get("readOnly") != Some(&Value::Bool(true)))
            .map(|entity| entity.identity.id.clone())
            .collect();
        doc.text.clear();
        self.input(
            "select-all-annotations",
            json!({"count": self.editor.selected.len()}),
        );
        cx.notify();
        true
    }

    /// Selects the drawings whose lines the dragged rectangle touches: what the eraser takes, on
    /// every page in the rectangle. The tool stays on until it has selected something.
    pub(super) fn select_drawings(&mut self, start: Point<Pixels>, end: Point<Pixels>, add: bool) {
        self.area = Some(Action::SelectDrawings);
        if distance(start, end) < DRAG_START || self.editor.busy() {
            return;
        }
        let pane = self.page_area();
        let end = end.clamp(&pane.origin, &pane.bottom_right());
        let area = Bounds::from_corners(start.min(&end), start.max(&end));
        let Some(doc) = &mut self.document else {
            return;
        };
        let Some(edits) = &doc.edits else {
            return;
        };
        let mut ids = if add {
            self.editor.selected.clone()
        } else {
            Vec::new()
        };
        for number in doc.text.placed_pages() {
            let Some(placement) = doc.text.placement(number) else {
                continue;
            };
            let page = doc.pages[number - 1];
            let placed = Placed { placement, page };
            for entity in edits.on_page(number as u32 - 1) {
                if entity.kind == Kind::Shape
                    && kinds::movable(entity)
                    && !ids.contains(&entity.identity.id)
                    && placed.line_enters(entity, area)
                {
                    ids.push(entity.identity.id.clone());
                }
            }
        }
        doc.text.clear();
        self.input("select-drawings", json!({"count": ids.len()}));
        self.editor.selected = ids;
        if !self.editor.selected.is_empty() {
            self.end_tool();
            self.hand = false;
        }
    }

    /// The framed annotation and its grip under the pointer: the selected one
    /// at its handles, or anywhere while a picture is being placed.
    fn frame_grip(&self, position: Point<Pixels>) -> Option<(&Document, &Entity, Grip)> {
        let doc = self.document.as_ref()?;
        if let Some(draft) = &self.editor.image {
            return Some((doc, draft, grip_at(doc, draft, position, true)));
        }
        if self.editor.selected.len() != 1 || self.editor.busy() || !self.can_annotate() {
            return None;
        }
        let entity = doc
            .edits
            .as_ref()?
            .get(&self.editor.selected[0])
            .filter(|e| kinds::resizable(e))?;
        let grip = grip_at(doc, entity, position, false);
        (grip != Grip::Move).then_some((doc, entity, grip))
    }

    /// The pointer over the frame that a press would take.
    pub(super) fn frame_cursor(&self, position: Point<Pixels>) -> Option<CursorStyle> {
        let (doc, entity, grip) = self.frame_grip(position)?;
        let placed = Placed::of(doc, entity)?;
        let frame = Frame::of(entity, placed.page)?;
        Some(match grip {
            Grip::Resize(handle) => resize_cursor(&placed, frame, handle),
            Grip::Rotate => CursorStyle::OpenHand,
            Grip::Move => {
                let inside = handle_in_painted_area(doc, entity, position)
                    && doc
                        .text
                        .pdf_point_on(entity.page_index as usize + 1, position)
                        .is_some_and(|pdf| frame.contains(marker_point(placed.page, pdf), 0.));
                if inside {
                    CursorStyle::OpenHand
                } else if self.hand {
                    return None;
                } else {
                    CursorStyle::Arrow
                }
            }
        })
    }

    /// The pointer of the gesture in progress. It holds wherever the pointer goes.
    pub(super) fn gesture_cursor(&self) -> Option<CursorStyle> {
        match self.drag {
            Some(Drag::Pan(..)) => return Some(CursorStyle::ClosedHand),
            Some(Drag::Area(..)) => return Some(CursorStyle::Crosshair),
            Some(Drag::Thumb(..)) => return Some(CursorStyle::Arrow),
            Some(Drag::HeldPage(_)) => return None,
            None => {}
        }
        if let Some(carry) = &self.editor.carry {
            // A press on the body that has not moved yet may still be a click.
            let click = carry.grip == Grip::Move && carry.press.is_some();
            return (carry.movable && !click).then_some(carry.cursor);
        }
        if self.editor.drawing() {
            return self.editor.tool.map(super::editor::Tool::cursor);
        }
        self.document
            .as_ref()
            .is_some_and(|doc| doc.text.dragging() && doc.text.pressed_link().is_none())
            .then_some(CursorStyle::IBeam)
    }

    /// The selected frame owns its handles, including a Shift-press
    /// to preserve image proportions instead of toggling selection.
    pub(super) fn frame_pointer(&mut self, position: Point<Pixels>) -> bool {
        let Some((doc, entity, grip)) = self.frame_grip(position) else {
            return false;
        };
        let page_index = entity.page_index;
        let Some(pdf) = doc.text.pdf_point_on(page_index as usize + 1, position) else {
            return false;
        };
        let page = doc.pages[page_index as usize];
        let at = marker_point(page, pdf);
        if grip == Grip::Move
            && (!handle_in_painted_area(doc, entity, position)
                || !Frame::of(entity, page).is_some_and(|f| f.contains(at, 0.)))
        {
            return false;
        }
        let cursor = match (grip, Placed::of(doc, entity), Frame::of(entity, page)) {
            (Grip::Resize(handle), Some(placed), Some(frame)) => {
                resize_cursor(&placed, frame, handle)
            }
            _ => CursorStyle::ClosedHand,
        };
        self.editor.carry = Some(Carry {
            id: entity.identity.id.clone(),
            page_index,
            start: at,
            last: at,
            press: Some(position),
            grip,
            cursor,
            shift: false,
            inline: None,
            open_on_click: false,
            movable: true,
            scroll: None,
        });
        true
    }

    pub(super) fn start_label_drag(
        &mut self,
        position: Point<Pixels>,
        grip: Grip,
        cursor: CursorStyle,
        rect: Rect,
    ) {
        self.editor.pointer = evb_pointer::current().source;
        let Some(note) = self.editor.label_draft().filter(|_| !self.editor.busy()) else {
            return;
        };
        let Some(doc) = &self.document else { return };
        let Some(pdf) = doc.text.pdf_point_on(note.page(), position) else {
            return;
        };
        let at = marker_point(doc.pages[note.page() - 1], pdf);
        self.editor.carry = Some(Carry {
            id: note.id().to_owned(),
            page_index: note.annotation().page_index,
            start: at,
            last: at,
            press: Some(position),
            grip,
            cursor,
            shift: false,
            inline: Some(rect),
            open_on_click: false,
            movable: true,
            scroll: None,
        });
    }

    /// Modified presses on empty paper still extend text or zoom to an area.
    /// In Hand mode only sticky-note markers accept Shift-click selection; labels,
    /// shapes and highlights stay non-interactive as in Stable's `.drag-mode`.
    pub(super) fn toggle_annotation(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_annotate()
            || self.editor.busy()
            || self.tool_for(self.editor.pointer, cx).is_some()
        {
            return false;
        }
        let hit = {
            let Some(doc) = &self.document else {
                return false;
            };
            if self.hand {
                doc.note_entity_at(position)
            } else {
                // By its line: a frame of the group can lie over a drawing to add.
                doc.entity_at_with_selection(position, &[])
            }
            .map(|entity| (entity.identity.id.clone(), entity.kind))
        };
        let Some((id, kind)) = hit else {
            return false;
        };
        if kind == Kind::Note {
            self.suppress_note_tooltip(&id, window, cx);
        }
        self.editor.toggle(id);
        self.document.as_mut().unwrap().text.clear();
        cx.notify();
        true
    }

    /// Add a highlight at the selection and open its comment. The markup
    /// itself remains if the user closes the field without writing a note.
    pub(super) fn comment_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.mark_selection(Action::Highlight, cx) {
            self.editor.select(Some(id));
            self.edit_selected(window, cx);
        }
    }

    /// Open a comment, sticky note or label from the page or comments pane.
    pub(super) fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editor.busy() {
            return false;
        }
        let Some(note) = self
            .editor
            .selected()
            .and_then(|id| self.document.as_ref()?.edits.as_ref()?.get(id))
            .and_then(NoteDraft::editing)
        else {
            return false;
        };
        self.edit_draft(note, window, cx);
        true
    }

    /// The annotation under a press, which it selects. Sticky notes open on a single non-drag
    /// click in both Hand and Select modes; other movable annotations start a carry and take the
    /// pointer; text markup leaves the press to text selection. Returns whether the press was taken.
    pub(super) fn annotation_pointer(
        &mut self,
        position: Point<Pixels>,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_annotate() || self.editor.busy() {
            return false;
        }
        let Some(doc) = &self.document else {
            return false;
        };
        let Some((page_index, at)) = doc.marker_at(position) else {
            self.editor.select(None);
            return false;
        };
        let hit = if self.hand {
            doc.note_entity_at(position)
        } else {
            doc.entity_at_with_selection(position, &self.editor.selected)
        };
        let Some(entity) = hit else {
            if !self.hand {
                self.editor.select(None);
            }
            return false;
        };
        let id = entity.identity.id.clone();
        let kind = entity.kind;
        let is_note = kind == Kind::Note;
        let member = self.editor.selected.contains(&id);
        let movable = kinds::movable(entity) || (member && kind == Kind::TextMarkup);
        self.record(json!({"event":"annotation-selected","kind":kind,"page":page_index + 1}));
        if is_note {
            self.suppress_note_tooltip(&id, window, cx);
        }
        if !member || clicks == 2 {
            self.editor.select(Some(id.clone()));
        }
        // A double click opens a label or markup comment. Sticky notes open on single click
        // release (below the 6 px drag threshold) so dragging a marker moves it without opening.
        if !is_note && clicks == 2 && self.edit_selected(window, cx) {
            window.prevent_default();
            return true;
        }
        if movable || is_note {
            self.start_move(id, (page_index, at), position, is_note, movable);
            return true;
        }
        false
    }

    pub(super) fn start_move(
        &mut self,
        id: String,
        (page_index, at): (u32, [f64; 2]),
        position: Point<Pixels>,
        open_on_click: bool,
        movable: bool,
    ) {
        self.document.as_mut().unwrap().text.clear();
        self.editor.carry = Some(Carry {
            id,
            page_index,
            start: at,
            last: at,
            press: Some(position),
            grip: Grip::Move,
            cursor: CursorStyle::ClosedHand,
            shift: false,
            inline: None,
            open_on_click,
            movable,
            scroll: None,
        });
    }

    /// Follows a carry with the pointer, within its page.
    pub(super) fn carry_to(&mut self, position: Point<Pixels>, shift: bool) -> bool {
        let Some(number) = self
            .editor
            .carry
            .as_ref()
            .map(|carry| carry.page_index as usize + 1)
        else {
            return false;
        };
        // Pointer delivery can precede the canvas repaint after a scroll.
        // Use the current geometry for both timer and ordinary input, but follow
        // the picture on screen while a zoom or page turn still holds it.
        let pdf = if let Some(geometry) = &self.geometry
            && self.page_turn_hold.is_none()
        {
            self.placements(&self.place(geometry, self.scale_factor), self.scale_factor)
                .into_iter()
                .find(|place| place.number == number)
                .map(|place| place.pdf_point(position))
        } else {
            self.document
                .as_ref()
                .and_then(|doc| doc.text.pdf_point_on(number, position))
        };
        let Some(carry) = self.editor.carry.as_mut() else {
            return false;
        };
        if let Some(press) = carry.press {
            let delta = position - press;
            if f32::from(delta.x).hypot(f32::from(delta.y)) < DRAG_START {
                return true;
            }
            carry.press = None;
            self.hide_carried();
        }
        let (Some(carry), Some(doc)) = (self.editor.carry.as_mut(), &self.document) else {
            return false;
        };
        if !carry.movable {
            return true;
        }
        let Some(page) = doc.pages.get(carry.page_index as usize).copied() else {
            return false;
        };
        // Off the page the pointer still carries; the move stays on the page.
        if let Some(pdf) = pdf {
            carry.last = marker_point(page, pdf);
            carry.shift = shift;
            if carry.grip == Grip::Move
                && carry.inline.is_none()
                && let Some(edits) = &doc.edits
            {
                let offset = carry.offset();
                let draft = self.editor.sticky_draft();
                let (dx, dy) = self
                    .editor
                    .image
                    .iter()
                    .chain(self.editor.selected.iter().filter_map(|id| {
                        edits
                            .get(id)
                            .or_else(|| draft.filter(|d| d.id() == id).map(NoteDraft::annotation))
                    }))
                    .filter_map(|entity| {
                        Some(Frame::of(entity, doc.pages[entity.page_index as usize])?.visible())
                    })
                    .fold(offset, |delta, bounds| kinds::clamp_delta(bounds, delta));
                let carry = self.editor.carry.as_mut().unwrap();
                carry.last = [carry.start[0] + dx, carry.start[1] + dy];
            }
        }
        true
    }

    /// Which screen axes `carry` may scroll along: moving and corner handles
    /// scroll both ways, a side handle only along the axis it moves, and
    /// rotating never scrolls.
    fn carry_scroll_axes(&self, carry: &Carry, place: Placement) -> (bool, bool) {
        let Grip::Resize(handle) = carry.grip else {
            return (carry.grip == Grip::Move, carry.grip == Grip::Move);
        };
        if handle[0] != 0. && handle[1] != 0. {
            return (true, true);
        }
        let fallback = (handle[0] != 0., handle[1] != 0.);
        let Some(doc) = &self.document else {
            return fallback;
        };
        let Some(&page) = doc.pages.get(carry.page_index as usize) else {
            return fallback;
        };
        let entity = self
            .editor
            .image
            .as_ref()
            .filter(|e| e.identity.id == carry.id)
            .or_else(|| {
                self.editor
                    .label_draft()
                    .filter(|d| d.id() == carry.id)
                    .map(NoteDraft::annotation)
            })
            .or_else(|| doc.edits.as_ref()?.get(&carry.id));
        let Some(frame) = entity.and_then(|e| Frame::of(e, page)) else {
            return fallback;
        };
        let placed = Placed {
            placement: place,
            page,
        };
        let way = placed.window(frame.at(handle)) - placed.window(frame.at([0., 0.]));
        let len = f32::from(way.x).hypot(f32::from(way.y));
        if len > 0. {
            (
                f32::from(way.x).abs() > len * 1e-3,
                f32::from(way.y).abs() > len * 1e-3,
            )
        } else {
            fallback
        }
    }

    /// Only scroll toward a part of the *carried page* beyond the measured pane.
    fn carry_scroll_delta(&self, position: Point<Pixels>) -> (f64, f64) {
        let Some(carry) = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| carry.press.is_none() && carry.movable && carry.grip != Grip::Rotate)
            .filter(|_| self.page_turn_hold.is_none())
        else {
            return (0., 0.);
        };
        let Some(geometry) = &self.geometry else {
            return (0., 0.);
        };
        let Some(place) = self
            .placements(&self.place(geometry, self.scale_factor), self.scale_factor)
            .into_iter()
            .find(|place| place.number == carry.page_index as usize + 1)
        else {
            return (0., 0.);
        };
        let (allow_x, allow_y) = self.carry_scroll_axes(carry, place);
        let f = |x: Pixels| f64::from(f32::from(x));
        let (x, y) = (f64::from(self.origin.0), f64::from(self.origin.1));
        let right = x + self.viewport.0;
        let bottom = y + self.viewport.1;
        let dx = if allow_x {
            carry_edge_delta(
                f(position.x),
                x,
                right,
                f(place.bounds.origin.x),
                f(place.bounds.bottom_right().x),
            )
        } else {
            0.
        };
        let mut dy = if allow_y {
            carry_edge_delta(
                f(position.y),
                y,
                bottom,
                f(place.bounds.origin.y),
                f(place.bounds.bottom_right().y),
            )
        } else {
            0.
        };
        // The ordinary scroll path turns paged rows at their ends. A carry
        // may reveal only its own page, so don't submit a row-turn packet.
        if !self.continuous {
            let max = (geometry.content_height - geometry.viewport_height).max(0.);
            if (dy > 0. && self.scroll.top >= max) || (dy < 0. && self.scroll.top <= 0.) {
                dy = 0.;
            }
        }
        (dx, dy)
    }

    pub(super) fn sync_carry_scroll(
        &mut self,
        position: Point<Pixels>,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let scrolls = self.carry_scroll_delta(position) != (0., 0.);
        let Some(carry) = &mut self.editor.carry else {
            return;
        };
        if !scrolls {
            carry.scroll = None;
        } else if let Some(scroll) = &mut carry.scroll {
            scroll.position = position;
            scroll.shift = shift;
        } else {
            let task = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(CARRY_INTERVAL).await;
                    if !this
                        .update(cx, |viewer, cx| viewer.tick_carry_scroll(cx))
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            });
            carry.scroll = Some(CarryScroll {
                position,
                shift,
                _task: task,
            });
        }
    }

    /// One step toward the held edge; false once there is nothing more to reveal.
    pub(super) fn tick_carry_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((position, shift)) = self
            .editor
            .carry
            .as_ref()
            .and_then(|carry| carry.scroll.as_ref())
            .map(|scroll| (scroll.position, scroll.shift))
        else {
            return false;
        };
        let (dx, dy) = self.carry_scroll_delta(position);
        let before = self.scroll;
        if (dx, dy) != (0., 0.) {
            self.scroll_by(dx, dy);
        }
        if self.scroll == before {
            if let Some(carry) = &mut self.editor.carry {
                carry.scroll = None;
            }
            return false;
        }
        self.carry_to(position, shift);
        cx.notify();
        true
    }

    /// Remove the transient display edit both on drop and on cancellation.
    pub(super) fn take_carry(&mut self) -> Option<Carry> {
        let carry = self.editor.carry.take()?;
        if carry.press.is_none()
            && carry.inline.is_none()
            && self.editor.image.is_none()
            && let Some(doc) = &mut self.document
        {
            doc.refresh_slices(None);
        }
        Some(carry)
    }

    /// Ends a carry: a non-drag click on a note marker opens it; a move joins the history.
    pub(super) fn drop_carry(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(carry) = self.take_carry() else {
            return false;
        };
        if carry.press.is_some() {
            if carry.open_on_click {
                self.editor.select(Some(carry.id));
                self.edit_selected(window, cx);
            }
            return true;
        }
        if !carry.movable {
            return true;
        }
        let (dx, dy) = carry.offset();
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
            return true;
        }
        if carry.inline.is_some() {
            self.drop_label(&carry, window, cx);
            return true;
        }
        if let Some(draft) = self.editor.image.as_mut() {
            let page = self.document.as_ref().unwrap().pages[carry.page_index as usize];
            if let Some(patch) = carry.patch(draft, page) {
                draft.fields.extend(patch);
                self.sync_picture(cx);
            }
            return true;
        }
        if matches!(carry.grip, Grip::Resize(_)) {
            let Some((doc, mut edits)) = self.edit_snapshot() else {
                return true;
            };
            let Some(patch) = edits
                .get(&carry.id)
                .and_then(|entity| carry.selection_patch(entity, doc, window))
            else {
                return true;
            };
            match edits.update(&carry.id, patch) {
                Ok(()) => {
                    self.record(json!({"event":"annotation-resized"}));
                    self.commit_edits(edits, cx);
                }
                Err(error) => self
                    .editor
                    .feedback_error("errors.annotation.update", &error),
            }
            return true;
        }
        let open_pin = self
            .editor
            .sticky_draft()
            .is_some_and(|d| d.id() == carry.id);
        if open_pin {
            if !self.flush_cards(false, Some(&carry.id), window, cx) {
                return true;
            }
            window.focus(&self.focus, cx);
        }
        self.move_selection(|_| (dx, dy), cx);
        if open_pin {
            self.follow_note_draft(None, cx);
        }
        true
    }

    fn move_selection(&mut self, delta: impl Fn(PageBox) -> (f64, f64), cx: &mut Context<Self>) {
        let Some((doc, mut edits)) = self.edit_snapshot() else {
            return;
        };
        // The same fraction of a keyboard step must fit on every page.
        let mut fraction = 1f64;
        let mut moves = Vec::new();
        for id in &self.editor.selected {
            let Some(entity) = edits.get(id) else {
                continue;
            };
            let page = doc.pages[entity.page_index as usize];
            let Some(frame) = Frame::of(entity, page) else {
                continue;
            };
            let bounds = frame.visible();
            let (dx, dy) = delta(page);
            let (x, y) = kinds::clamp_delta(bounds, (dx, dy));
            if dx != 0. {
                fraction = fraction.min(x / dx);
            }
            if dy != 0. {
                fraction = fraction.min(y / dy);
            }
            moves.push((id.as_str(), dx, dy));
        }
        if fraction <= 0. {
            return;
        }
        match edits.change_selection(
            moves
                .into_iter()
                .map(|(id, dx, dy)| (id, AnnotationEdit::Move(dx * fraction, dy * fraction))),
        ) {
            Ok(true) => {
                self.record(json!({"event":"annotation-moved"}));
                self.commit_edits(edits, cx);
            }
            Ok(false) => {}
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.update", &error),
        }
    }

    /// The `delete-annotation` command on the selected annotation.
    /// The selected annotation for the diagnostic log: its identity, page and frame in marker space.
    pub(super) fn selected_json(&self) -> Value {
        let Some(entity) = self.editor.selected().and_then(|id| {
            self.document
                .as_ref()
                .and_then(|doc| doc.edits.as_ref())
                .and_then(|edits| edits.get(id))
        }) else {
            return Value::Null;
        };
        let rect = kinds::bounds(entity)
            .map(|b| json!([b.left, b.top, b.width, b.height]))
            .unwrap_or(Value::Null);
        json!({"id": entity.identity.id, "page": entity.page_index + 1, "rect": rect, "count":self.editor.selected.len()})
    }

    pub(super) fn delete_annotation(&mut self, cx: &mut Context<Self>) {
        self.delete_annotations(&self.editor.selected.clone(), cx);
    }

    pub(super) fn delete_annotations(&mut self, ids: &[String], cx: &mut Context<Self>) -> bool {
        if self.editor.busy() {
            return false;
        }
        let Some(mut edits) = self.document.as_ref().and_then(|doc| doc.edits.clone()) else {
            return false;
        };
        let deleted = match edits
            .change_selection(ids.iter().map(|id| (id.as_str(), AnnotationEdit::Delete)))
        {
            Ok(true) => {
                if !self.commit_edits(edits, cx) {
                    return false;
                }
                self.editor.select(None);
                self.record(json!({"event":"annotation-deleted"}));
                true
            }
            Ok(false) => false,
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.delete", &error);
                false
            }
        };
        cx.notify();
        deleted
    }

    fn selected_is_note(&self) -> bool {
        self.editor.selected.len() == 1
            && self
                .editor
                .selected()
                .and_then(|id| self.document.as_ref()?.edits.as_ref()?.get(id))
                .is_some_and(|entity| entity.kind == Kind::Note)
    }

    /// Steps keyboard focus across visible sticky-note markers in reading order.
    pub(super) fn step_note_marker(
        &mut self,
        reverse: bool,
        bounds: gpui::Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let visible: Vec<String> = {
            let Some(doc) = &self.document else {
                return false;
            };
            let Some(edits) = &doc.edits else {
                return false;
            };
            let mut markers: Vec<(u32, i32, i32, String)> =
                doc.text
                    .placed_pages()
                    .flat_map(|number| edits.on_page(number as u32 - 1))
                    .filter(|entity| entity.kind == Kind::Note)
                    .filter_map(|entity| {
                        let center = doc.note_pin_center(entity)?;
                        let number = entity.page_index as usize + 1;
                        (bounds.contains(&center) && doc.text.painted_contains(number, center))
                            .then(|| {
                                (
                                    entity.page_index,
                                    f32::from(center.y).round() as i32,
                                    f32::from(center.x).round() as i32,
                                    entity.identity.id.clone(),
                                )
                            })
                    })
                    .collect();
            markers.sort();
            markers.into_iter().map(|(_, _, _, id)| id).collect()
        };
        if visible.is_empty() {
            self.editor.note_tooltip.clear_keyboard();
            return false;
        }
        let current = self
            .editor
            .note_tooltip
            .keyboard_focused_id()
            .and_then(|id| visible.iter().position(|candidate| candidate == id));
        let next = match (current, reverse) {
            (None, false) => Some(0),
            (None, true) => Some(visible.len() - 1),
            (Some(index), false) if index + 1 < visible.len() => Some(index + 1),
            (Some(index), true) if index > 0 => Some(index - 1),
            _ => None,
        };
        if let Some(index) = next {
            let id = visible[index].clone();
            self.editor.select(Some(id.clone()));
            self.focus_note_marker_keyboard(id, window, cx);
            true
        } else {
            self.editor.note_tooltip.clear_keyboard();
            if self.selected_is_note() {
                self.editor.select(None);
            }
            false
        }
    }

    /// Keyboard focus moves to one sticky note, as Tab moves it.
    pub(super) fn focus_note_marker(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(doc) = &mut self.document {
            doc.text.leave_link();
        }
        self.editor.select(Some(id.to_owned()));
        window.focus(&self.focus, cx);
        self.focus_note_marker_keyboard(id.to_owned(), window, cx);
    }

    /// Keyboard focus moves to one link, as Tab moves it.
    pub(super) fn focus_link(&mut self, key: LinkKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(doc) = &mut self.document {
            doc.text.focus_link(key);
        }
        self.release_annotation_focus(window, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Delete and the arrow keys act on the selected annotation, so none stays selected when focus
    /// moves to a link or a passage.
    pub(super) fn release_annotation_focus(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.link_tip_leave(cx);
        crate::ui::WindowOverlays::arm_tooltips(window, cx);
        self.editor.note_tooltip.clear_keyboard();
        self.editor.select(None);
    }

    /// Keys on a selected annotation: Delete or Backspace removes it, Escape releases it, arrows move it.
    pub(super) fn annotation_key(
        &mut self,
        key: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.image.is_some() || self.editor.picture_pending() {
            if matches!(key, "enter" | "escape") {
                self.finish_image(key == "enter", cx);
                return true;
            }
            return false;
        }
        if self.editor.selected.is_empty() {
            return false;
        }
        match key {
            "delete" | "backspace" => self.delete_annotation(cx),
            "escape" => {
                self.editor.select(None);
                self.dismiss_note_tooltip(window, cx);
            }
            "enter" => {
                self.edit_selected(window, cx);
            }
            "space" if !shift && self.selected_is_note() => {
                self.edit_selected(window, cx);
            }
            "left" | "right" | "up" | "down" => {
                let directions = ["right", "down", "left", "up"];
                let index = directions.iter().position(|name| *name == key).unwrap();
                let key = directions[(index + 4 - usize::from(self.rotation / 90)) % 4];
                self.move_selection(|page| nudge(page, key, shift).unwrap(), cx);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Paints the annotations that belong to the held picture during a page turn
    /// so sticky-note icons and overlays do not vanish while the previous page stays on screen.
    pub(super) fn paint_held_annotations(
        &self,
        window: &mut Window,
        places: &[Placement],
        cx: &gpui::App,
    ) -> Vec<usize> {
        let Some(doc) = &self.document else {
            return Vec::new();
        };
        if doc.edits.is_none() {
            return Vec::new();
        }
        let dark = cx.global::<crate::shell::settings::Settings>().active.dark;
        let erasing = self
            .editor
            .eraser
            .as_ref()
            .map_or(&[][..], |s| s.ids.as_slice());
        let mut painted = Vec::new();
        let shown = places.iter().map(|place| place.number);
        for entity in shown.flat_map(|number| doc.painted_on(number as u32 - 1)) {
            if self.editor.editing_label() == Some(entity.identity.id.as_str())
                || erasing.contains(&entity.identity.id)
            {
                continue;
            }
            if self.label_pictures.paint(window, doc, entity, Some(places))
                || paint_raster(window, doc, entity, Some(places), self.rotation)
                || paint_entity(window, doc, entity, Some(places), 1.0, dark, cx)
            {
                painted.push(entity.page_index as usize + 1);
            }
        }
        painted
    }

    /// Paints the pending annotations the engine does not draw, the carried one where the pointer holds
    /// it, and the selection's outline.
    pub(super) fn paint_annotations(&self, window: &mut Window, cx: &gpui::App) -> Vec<usize> {
        #[cfg(test)]
        PLACEMENTS.set(0);
        #[cfg(test)]
        INK_MASKS.with(|masks| masks.borrow_mut().clear());
        #[cfg(test)]
        self.painted_resize_handles.borrow_mut().clear();
        let Some(doc) = &self.document else {
            return Vec::new();
        };
        let Some(edits) = &doc.edits else {
            return Vec::new();
        };
        let dark = cx.global::<crate::shell::settings::Settings>().active.dark;
        let carry = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| carry.press.is_none() && carry.movable);
        let erasing = self
            .editor
            .eraser
            .as_ref()
            .map_or(&[][..], |s| s.ids.as_slice());
        let mut painted = Vec::new();
        let shown = doc.text.placed_pages();
        for entity in shown.flat_map(|number| doc.painted_on(number as u32 - 1)) {
            if self.editor.editing_label() == Some(entity.identity.id.as_str())
                || erasing.contains(&entity.identity.id)
                || (carry.is_some() && self.editor.selected.contains(&entity.identity.id))
            {
                continue;
            }
            if self.label_pictures.paint(window, doc, entity, None)
                || paint_raster(window, doc, entity, None, self.rotation)
                || paint_entity(window, doc, entity, None, 1.0, dark, cx)
            {
                painted.push(entity.page_index as usize + 1);
            }
        }
        for id in erasing {
            if let Some(entity) = edits.get(id) {
                paint_entity(window, doc, entity, None, 0.25, dark, cx);
            }
        }
        for entity in self
            .editor
            .image
            .iter()
            .chain(self.editor.selected.iter().filter_map(|id| edits.get(id)))
            .filter(|entity| {
                self.editor.editing_label() != Some(entity.identity.id.as_str())
                    && !erasing.contains(&entity.identity.id)
            })
        {
            let handles = self.editor.image.is_some() || self.editor.selected.len() == 1;
            let active_handle = carry.and_then(|c| match c.grip {
                Grip::Resize(handle) => Some(handle),
                _ => None,
            });
            let keyboard_focused =
                self.editor.note_tooltip.keyboard_focused_id() == Some(entity.identity.id.as_str());
            let Some(carry) = carry else {
                if self.editor.image.is_some() {
                    paint_raster(window, doc, entity, None, self.rotation);
                }
                outline(
                    window,
                    doc,
                    entity,
                    handles,
                    None,
                    dark,
                    keyboard_focused,
                    #[cfg(test)]
                    &self.painted_resize_handles,
                    cx,
                );
                continue;
            };
            let mut moved = entity.clone();
            if let Some(patch) = carry.selection_patch(entity, doc, window) {
                moved.fields.extend(patch);
            }
            if !self.label_pictures.paint(window, doc, &moved, None)
                && !paint_raster(window, doc, &moved, None, self.rotation)
            {
                paint_entity(window, doc, &moved, None, 0.7, dark, cx);
            }
            outline(
                window,
                doc,
                &moved,
                handles,
                active_handle,
                dark,
                keyboard_focused,
                #[cfg(test)]
                &self.painted_resize_handles,
                cx,
            );
        }
        if let Some((number, rect)) = self.label_preview()
            && let Some(placement) = doc.text.placement(number)
        {
            let placed = Placed {
                placement,
                page: doc.pages[number - 1],
            };
            stroke_path(
                window,
                &placed.corners(rect),
                SELECTION_OUTLINE_WIDTH,
                true,
                selection_color(),
            );
        }
        // The figure being dragged out, in its tool's style.
        if let Some(sketch) = &self.editor.sketch
            && let serde_json::Value::Object(fields) = self.sketch_fields(sketch, cx)
        {
            let preview = Entity {
                kind: Kind::Shape,
                identity: crate::history::annotations::Identity {
                    id: String::new(),
                    pdf_ref: None,
                },
                page_index: sketch.page_index,
                revision: 0,
                persisted_revision: -1,
                deleted: false,
                author: None,
                materialized: false,
                image_data: None,
                fields,
            };
            paint_entity(window, doc, &preview, None, 0.8, dark, cx);
        }
        // The stroke being drawn, in the draw tool's style.
        if let Some(stroke) = &self.editor.stroke
            && let (Some(placement), Some(page)) = (
                doc.text.placement(stroke.page_index as usize + 1),
                doc.pages.get(stroke.page_index as usize).copied(),
            )
        {
            let placed = Placed { placement, page };
            let (ink, opacity) = self.tool_style(crate::shell::commands::Action::Draw, cx);
            let width = cx
                .global::<crate::shell::settings::Settings>()
                .active
                .annotation_styles
                .ink_thickness as f32
                * placed.scale();
            if let Some(ink) = color(Some(&Value::String(ink.into())), opacity as f32) {
                let bounds = placement.bounds;
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for path in &stroke.paths {
                        let points: Vec<Point<Pixels>> =
                            path.iter().map(|p| placed.window(*p)).collect();
                        ink_path(window, &points, width, ink)
                    }
                });
            }
        }
        if let Some([surround, ring]) = self.pen_ring(cx) {
            #[expect(clippy::disallowed_methods, reason = "document: paint")]
            window.paint_quad(surround);
            #[expect(clippy::disallowed_methods, reason = "document: paint")]
            window.paint_quad(ring);
        }
        painted
    }
}

// Measured from `app/assets/css/pdf-viewer.css` (.pdf-annotation-selection-handles / handle):
// 1 px solid `--app-toolbar-focus-ring` outline, with shared `ui::handle` grips.
const SELECTION_OUTLINE: u32 = crate::ui::tokens::LIGHT.toolbar_focus_ring;
const SELECTION_OUTLINE_WIDTH: f32 = 1.0;

#[expect(clippy::disallowed_methods, reason = "document: colour")]
fn selection_color() -> Hsla {
    gpui::rgba(SELECTION_OUTLINE).into()
}

pub(super) fn color(value: Option<&Value>, alpha: f32) -> Option<Hsla> {
    let [r, g, b] = kinds::rgb(value)?;
    #[expect(clippy::disallowed_methods, reason = "document: colour")]
    let mut color: Hsla = gpui::rgb(u32::from_be_bytes([0, r, g, b])).into();
    color.a = alpha;
    Some(color)
}

#[cfg(test)]
thread_local! {
    pub(super) static PLACEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static INK_MASKS: std::cell::RefCell<Vec<Bounds<Pixels>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct Placed {
    placement: Placement,
    page: PageBox,
}

impl Placed {
    fn of(doc: &Document, entity: &Entity) -> Option<Self> {
        Self::on(doc, entity, None)
    }

    fn on(doc: &Document, entity: &Entity, held: Option<&[Placement]>) -> Option<Self> {
        let number = entity.page_index as usize + 1;
        #[cfg(test)]
        PLACEMENTS.set(PLACEMENTS.get() + 1);
        let placement = match held {
            Some(places) => places
                .iter()
                .find(|place| place.number == number)
                .copied()?,
            None => doc.text.placement(number)?,
        };
        Some(Self {
            placement,
            page: *doc.pages.get(entity.page_index as usize)?,
        })
    }

    /// A marker point in window pixels.
    fn window(&self, [u, v]: [f64; 2]) -> Point<Pixels> {
        let [x, y] = pdf_point(self.page, [u, v]);
        let [a, b, c, d, e, f] = self.placement.matrix;
        point(
            px((a * x + c * y + e) as f32),
            px((b * x + d * y + f) as f32),
        )
    }

    /// Window pixels per PDF point.
    fn scale(&self) -> f32 {
        let [a, b, c, d, ..] = self.placement.matrix;
        (a * d - b * c).abs().sqrt() as f32
    }

    /// The same window-space outline for painting and the pen eraser.
    fn shape_paths(&self, entity: &Entity) -> Vec<Vec<Point<Pixels>>> {
        let Some(rect) = rect_field(entity, "rect") else {
            return Vec::new();
        };
        let project = |points: &Value| {
            marker_points(Some(points))
                .into_iter()
                .map(|p| self.window(p))
                .collect()
        };
        match entity.fields["tool"].as_str().unwrap_or("rectangle") {
            "rectangle" => vec![self.corners(rect).to_vec()],
            "circle" => {
                let (cx, cy) = (rect.left + rect.width / 2., rect.top + rect.height / 2.);
                vec![
                    (0..48)
                        .map(|i| {
                            let a = std::f64::consts::TAU * f64::from(i) / 48.;
                            self.window([
                                cx + rect.width / 2. * a.cos(),
                                cy + rect.height / 2. * a.sin(),
                            ])
                        })
                        .collect(),
                ]
            }
            "line" | "arrow" => {
                let ends = marker_points(entity.fields.get("points"));
                match (ends.first(), ends.last()) {
                    (Some(&a), Some(&b)) => vec![vec![self.window(a), self.window(b)]],
                    _ => Vec::new(),
                }
            }
            _ => match entity.fields.get("strokes").and_then(Value::as_array) {
                Some(strokes) if !strokes.is_empty() => strokes.iter().map(project).collect(),
                _ => entity
                    .fields
                    .get("points")
                    .into_iter()
                    .map(project)
                    .collect(),
            },
        }
    }

    fn shape_width(&self, entity: &Entity) -> f32 {
        entity
            .fields
            .get("strokeWidth")
            .and_then(Value::as_f64)
            .unwrap_or(1.) as f32
            * self.scale()
    }

    fn corners(&self, rect: Rect) -> [Point<Pixels>; 4] {
        let (l, t, r, b) = (
            rect.left,
            rect.top,
            rect.left + rect.width,
            rect.top + rect.height,
        );
        [
            self.window([l, t]),
            self.window([r, t]),
            self.window([r, b]),
            self.window([l, b]),
        ]
    }
}

fn lerp(start: Point<Pixels>, end: Point<Pixels>, at: f32) -> Point<Pixels> {
    let (x0, y0) = (f32::from(start.x), f32::from(start.y));
    let (x1, y1) = (f32::from(end.x), f32::from(end.y));
    point(px(x0 + (x1 - x0) * at), px(y0 + (y1 - y0) * at))
}

fn distance(a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    let (dx, dy) = (f32::from(b.x - a.x), f32::from(b.y - a.y));
    (dx * dx + dy * dy).sqrt()
}

fn stroke_path(
    window: &mut Window,
    points: &[Point<Pixels>],
    width: f32,
    closed: bool,
    color: Hsla,
) {
    if let Some(path) = polygon(points, Some(width), closed) {
        window.paint_path(path, color);
    }
}

fn polygon(points: &[Point<Pixels>], width: Option<f32>, closed: bool) -> Option<gpui::Path> {
    if points.len() < 2 {
        return None;
    }
    let mut path = width.map_or_else(PathBuilder::fill, |w| PathBuilder::stroke(px(w.max(1.))));
    path.add_polygon(points, closed);
    path.build().ok()
}

/// Freehand ink, with the round ends and joins its saved PDF appearance has.
fn ink_path(window: &mut Window, points: &[Point<Pixels>], width: f32, color: Hsla) {
    if let Some(path) = ink_outline(points, width) {
        #[cfg(test)]
        INK_MASKS.with(|masks| masks.borrow_mut().push(window.content_mask().bounds));
        window.paint_path(path, color);
    }
}

/// A single point, the pen just put down, is a dot like the one it leaves when lifted.
fn ink_outline(points: &[Point<Pixels>], width: f32) -> Option<gpui::Path> {
    let &first = points.first()?;
    let mut path =
        PathBuilder::default().with_style(gpui::PathStyle::Stroke(gpui::StrokeOptions {
            line_width: width.max(1.0),
            line_cap: gpui::LineCap::Round,
            line_join: gpui::LineJoin::Round,
            ..Default::default()
        }));
    if points.len() == 1 {
        path.add_polygon(&[first, first + point(px(0.1), px(0.))], false);
    } else {
        path.add_polygon(points, false);
    }
    path.build().ok()
}

/// Freehand ink; imported polygons and polylines share its tool but keep their own line ends.
fn is_ink(entity: &Entity) -> bool {
    entity.fields.get("tool").and_then(Value::as_str) == Some("draw")
        && !matches!(
            entity.fields.get("pdfSubtype").and_then(Value::as_str),
            Some("Polygon" | "PolyLine")
        )
}

fn fill(window: &mut Window, points: &[Point<Pixels>], color: Hsla) {
    if let Some(path) = polygon(points, None, true) {
        window.paint_path(path, color);
    }
}

fn rect_field(entity: &Entity, key: &str) -> Option<Rect> {
    serde_json::from_value(entity.fields.get(key)?.clone()).ok()
}

fn marker_points(value: Option<&Value>) -> Vec<[f64; 2]> {
    value
        .and_then(Value::as_array)
        .map(|points| {
            points
                .iter()
                .filter_map(|p| Some([p.get("x")?.as_f64()?, p.get("y")?.as_f64()?]))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a shape's path closes back to its starting point and accepts a fill.
/// Shared by the pending-annotation painter and the eraser/click hit-tester so
/// imported PDF `Polygon` annotations keep their closing edge and fill while edited.
pub(super) fn shape_is_closed(entity: &Entity) -> bool {
    let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
    matches!(tool, "rectangle" | "circle" | "polygon")
        || entity.fields.get("pdfSubtype").and_then(Value::as_str) == Some("Polygon")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrowKind {
    Open,
    Closed,
}

fn parse_arrow_style(style: Option<&str>, default_closed: bool) -> Option<ArrowKind> {
    match style {
        Some(s) if s.eq_ignore_ascii_case("closedarrow") => Some(ArrowKind::Closed),
        Some(s) if s.eq_ignore_ascii_case("openarrow") => Some(ArrowKind::Open),
        Some(_) => None,
        None if default_closed => Some(ArrowKind::Closed),
        None => None,
    }
}

/// Computes start and end arrowheads matching Stable's `PdfShapeAnnotation.vue`.
fn line_arrowheads(
    entity: &Entity,
    a: Point<Pixels>,
    b: Point<Pixels>,
    width: f32,
) -> Vec<(ArrowKind, [Point<Pixels>; 3])> {
    let tool = entity.fields["tool"].as_str().unwrap_or("");
    let start_style = parse_arrow_style(
        entity.fields.get("lineStartStyle").and_then(Value::as_str),
        false,
    );
    let end_style = parse_arrow_style(
        entity.fields.get("lineEndStyle").and_then(Value::as_str),
        tool == "arrow",
    );
    let mut out = Vec::new();
    for (kind, tip, other) in [(start_style, a, b), (end_style, b, a)] {
        let Some(kind) = kind else {
            continue;
        };
        let (dx, dy) = (f32::from(tip.x - other.x), f32::from(tip.y - other.y));
        let length = dx.hypot(dy);
        if length <= 0.001 {
            continue;
        }
        let head = (length * 0.4).min((width * 10.).max(6.));
        let half = head * 0.35;
        let (ux, uy) = (dx / length, dy / length);
        let left = point(
            tip.x - px(ux * head + uy * half),
            tip.y - px(uy * head - ux * half),
        );
        let right = point(
            tip.x - px(ux * head - uy * half),
            tip.y - px(uy * head + ux * half),
        );
        out.push((kind, [left, tip, right]));
    }
    out
}

fn painted_clips<'a>(
    doc: &'a Document,
    placed: &'a Placed,
    held: Option<&[Placement]>,
) -> &'a [Bounds<Pixels>] {
    if held.is_some() {
        std::slice::from_ref(&placed.placement.bounds)
    } else {
        doc.text.painted_bounds(placed.placement.number)
    }
}

/// Full pages already have a single mask. Only split pages replay a built path.
fn paint_bands(
    window: &mut Window,
    bands: Option<&[Bounds<Pixels>]>,
    extent: Option<Bounds<Pixels>>,
    mut draw: impl FnMut(&mut Window),
) -> bool {
    let Some(bands) = bands else {
        draw(window);
        return true;
    };
    let mut painted = false;
    for &bounds in bands {
        if extent.is_none_or(|rect| bounds.intersects(&rect)) {
            window.with_content_mask(Some(ContentMask { bounds }), &mut draw);
            painted = true;
        }
    }
    painted
}

/// One pending annotation in the style its writer will give it, clipped to its painted page areas.
fn paint_entity(
    window: &mut Window,
    doc: &Document,
    entity: &Entity,
    held: Option<&[Placement]>,
    alpha: f32,
    dark: bool,
    cx: &gpui::App,
) -> bool {
    // The page picture already includes these via multiply_highlights.
    if multiply::is_highlight(entity) {
        return false;
    }
    let Some(placed) = Placed::on(doc, entity, held) else {
        return false;
    };
    let bands = if held.is_some() {
        None
    } else {
        doc.text.partial_painted_bounds(placed.placement.number)
    };
    if matches!(bands, Some([])) {
        return false;
    }
    let opacity = entity
        .fields
        .get("opacity")
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;
    let draw = |window: &mut Window| {
        let mut painted = false;
        let mut paint = |path: Option<gpui::Path>, ink: Hsla, extent| {
            if let Some(path) = path {
                if bands.is_none() {
                    #[cfg(test)]
                    INK_MASKS.with(|masks| masks.borrow_mut().push(window.content_mask().bounds));
                    window.paint_path(path, ink);
                    painted = true;
                } else {
                    painted |= paint_bands(window, bands, extent, |window| {
                        #[cfg(test)]
                        INK_MASKS
                            .with(|masks| masks.borrow_mut().push(window.content_mask().bounds));
                        window.paint_path(path.clone(), ink)
                    });
                }
            }
        };
        match entity.kind {
            Kind::TextMarkup => {
                let lines: Vec<Rect> =
                    serde_json::from_value(entity.fields["quadPoints"].clone()).unwrap_or_default();
                let subtype = entity.fields["subtype"].as_str().unwrap_or("Highlight");
                let Some(ink) = color(entity.fields.get("color"), opacity * alpha) else {
                    return false;
                };
                let quads = lines.into_iter().map(|r| {
                    let (l, t, right, bottom) = (r.left, r.top, r.left + r.width, r.top + r.height);
                    [[l, t], [right, t], [l, bottom], [right, bottom]].map(|p| {
                        let [x, y] = pdf_point(placed.page, p);
                        (x, y)
                    })
                });
                let [a, b, c, d, e, f] = placed.placement.matrix;
                let project = |(x, y)| {
                    point(
                        px((a * x + c * y + e) as f32),
                        px((b * x + d * y + f) as f32),
                    )
                };
                for stroke in strokes::strokes(subtype, quads) {
                    let line_width = stroke.width as f32 * placed.scale();
                    let mut path = PathBuilder::default().with_style(gpui::PathStyle::Stroke(
                        gpui::StrokeOptions {
                            line_width,
                            line_cap: gpui::LineCap::Round,
                            line_join: gpui::LineJoin::Round,
                            ..Default::default()
                        },
                    ));
                    let start = project(stroke.start);
                    let mut extent = bands.map(|_| Bounds::new(start, gpui::Size::default()));
                    let mut project = |p| {
                        let point = project(p);
                        if let Some(bounds) = &mut extent {
                            *bounds = bounds.union(&Bounds::new(point, gpui::Size::default()));
                        }
                        point
                    };
                    path.move_to(start);
                    for segment in stroke.segments() {
                        match segment {
                            strokes::Segment::Line(end) => path.line_to(project(end)),
                            strokes::Segment::Curve(a, b, end) => {
                                path.cubic_bezier_to(project(end), project(a), project(b))
                            }
                        }
                    }
                    paint(
                        path.build().ok(),
                        ink,
                        extent.map(|b| b.dilate(px(line_width))),
                    );
                }
            }
            Kind::Note => {
                let Some(position) = rect_field(entity, "position") else {
                    return false;
                };
                let corners = placed.corners(position);
                let mut cx_sum = 0.0_f32;
                let mut cy_sum = 0.0_f32;
                for corner in corners {
                    cx_sum += f32::from(corner.x);
                    cy_sum += f32::from(corner.y);
                }
                let center = point(px(cx_sum * 0.25), px(cy_sum * 0.25));
                let radius = crate::ui::tokens::NOTE_ANCHOR_SIZE * 0.5;
                let note_theme =
                    crate::shell::theme::Theme::note(dark, kinds::rgb(entity.fields.get("color")));
                let circle: Vec<Point<Pixels>> = (0..24)
                    .map(|i| {
                        let angle = std::f32::consts::TAU * i as f32 / 24.0;
                        point(
                            center.x + px(angle.cos() * radius),
                            center.y + px(angle.sin() * radius),
                        )
                    })
                    .collect();
                let extent = bands.map(|_| {
                    Bounds::centered_at(center, gpui::size(px(radius * 2.), px(radius * 2.)))
                });
                paint(
                    polygon(&circle, None, true),
                    note_theme.pin_bg.opacity(alpha),
                    extent,
                );
                paint(
                    polygon(&circle, Some(1.), true),
                    note_theme.pin_border.opacity(alpha),
                    extent,
                );
                painted |= paint_bands(window, bands, extent, |window| {
                    let _ = window.paint_svg(
                        Bounds::centered_at(center, gpui::size(px(10.), px(10.))),
                        "ph:chat-circle-text".into(),
                        None,
                        gpui::TransformationMatrix::default(),
                        note_theme.pin_fg.opacity(alpha),
                        cx,
                    );
                });
            }
            Kind::TextBox | Kind::PlacedImage => {
                // A FreeText note without its preview yet, or a picture without its pixels.
                if let Some(frame) = Frame::of(entity, placed.page) {
                    #[expect(clippy::disallowed_methods, reason = "document: colour")]
                    let edge = color(entity.fields.get("color"), alpha)
                        .unwrap_or(hsla(0., 0., 0.3, alpha));
                    let corners = frame_corners(&placed, frame);
                    paint(
                        polygon(&corners, Some(1.), true),
                        edge,
                        bands.map(|_| placement::enclosing(corners)),
                    );
                }
            }
            Kind::Shape => {
                let width = placed.shape_width(entity);
                #[expect(clippy::disallowed_methods, reason = "document: colour")]
                let ink = color(entity.fields.get("strokeColor"), opacity * alpha).unwrap_or(hsla(
                    0.,
                    0.,
                    0.,
                    opacity * alpha,
                ));
                let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
                let closed = shape_is_closed(entity);
                for path in placed.shape_paths(entity) {
                    let extent = bands.and_then(|_| {
                        path.iter()
                            .map(|&p| Bounds::new(p, gpui::Size::default()))
                            .reduce(|a, b| a.union(&b))
                            .map(|b| b.dilate(px(width.max(1.))))
                    });
                    if closed
                        && let Some(fill_ink) = color(entity.fields.get("fill"), opacity * alpha)
                    {
                        paint(polygon(&path, None, true), fill_ink, extent);
                    }
                    if is_ink(entity) {
                        paint(ink_outline(&path, width), ink, extent);
                    } else {
                        paint(polygon(&path, Some(width), closed), ink, extent);
                    }
                    if matches!(tool, "line" | "arrow")
                        && let [a, b] = path[..]
                    {
                        for (kind, tri) in line_arrowheads(entity, a, b, width) {
                            match kind {
                                ArrowKind::Closed => paint(polygon(&tri, None, true), ink, extent),
                                ArrowKind::Open => {
                                    paint(polygon(&tri, Some(width), false), ink, extent)
                                }
                            }
                        }
                    }
                }
            }
        }
        painted
    };
    if bands.is_some() {
        draw(window)
    } else {
        window.with_content_mask(
            Some(ContentMask {
                bounds: placed.placement.bounds,
            }),
            draw,
        )
    }
}

/// A placed picture in its rectangle; false while the view has no pixels of it.
fn paint_raster(
    window: &mut Window,
    doc: &Document,
    entity: &Entity,
    held: Option<&[Placement]>,
    view_rotation: u16,
) -> bool {
    if entity.kind != Kind::PlacedImage {
        return false;
    }
    let Some(placed) = Placed::on(doc, entity, held) else {
        return false;
    };
    let Some(frame) = Frame::of(entity, placed.page) else {
        return false;
    };
    let corners = frame_corners(&placed, frame);
    let extent =
        [1, 3].map(|i| (distance(corners[0], corners[i]) * window.scale_factor()).round() as u32);
    let Some(image) = doc.pictures.borrow_mut().get(
        &entity.identity.id,
        &entity.fields["image"],
        entity.image_data_base64(),
        f64::from(view_rotation) + frame.rotation,
        extent,
    ) else {
        return false;
    };
    let bounds = placement::enclosing(corners);
    let clips = painted_clips(doc, &placed, held);
    let mut painted = false;
    for &clip in clips {
        if !clip.intersects(&bounds) {
            continue;
        }
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            let _ = window.paint_image(
                bounds,
                bounds,
                gpui::Corners::default(),
                image.clone(),
                0,
                false,
            );
        });
        painted = true;
    }
    painted
}

fn frame_corners(placed: &Placed, frame: Frame) -> [Point<Pixels>; 4] {
    [0, 2, 4, 6].map(|i| placed.window(frame.at(HANDLES[i])))
}

/// Whether a handle at window `center` sits in the painted area of `entity`'s
/// page. On a complete page, any handle on a painted page is admitted (even on
/// the right or bottom edge where half-open `Bounds::contains` is false). On a
/// partly revealed page, only handles inside a painted sharp band are drawn and
/// accepted.
fn handle_in_painted_area(doc: &Document, entity: &Entity, center: Point<Pixels>) -> bool {
    let number = entity.page_index as usize + 1;
    if let Some(partial) = doc.text.partial_painted_bounds(number) {
        partial.iter().any(|band| band.contains(&center))
    } else {
        !doc.text.painted_bounds(number).is_empty()
    }
}

/// Resize handles of `entity` that lie in its page's painted area. Shared by
/// drawing (`outline`) and pointer hit-testing (`grip_at`) so every handle is
/// visible and interactive by the exact same rule.
fn painted_resize_handles(
    doc: &Document,
    entity: &Entity,
    placed: &Placed,
    frame: Frame,
) -> Vec<(Handle, Point<Pixels>)> {
    HANDLES
        .into_iter()
        .filter_map(|handle| {
            let center = placed.window(frame.at(handle));
            handle_in_painted_area(doc, entity, center).then_some((handle, center))
        })
        .collect()
}

fn grip_at(doc: &Document, entity: &Entity, position: Point<Pixels>, placing: bool) -> Grip {
    if !handle_in_painted_area(doc, entity, position) {
        return Grip::Move;
    }
    let Some(placed) = Placed::of(doc, entity) else {
        return Grip::Move;
    };
    let Some(frame) = Frame::of(entity, placed.page) else {
        return Grip::Move;
    };
    if placing {
        let rotate = placement::rotate_handle(&placed, frame);
        if rotate.contains(&position) && handle_in_painted_area(doc, entity, rotate.center()) {
            return Grip::Rotate;
        }
    }
    painted_resize_handles(doc, entity, &placed, frame)
        .into_iter()
        .map(|(handle, center)| (handle, distance(position, center)))
        .filter(|(_, d)| *d <= crate::ui::handle::CATCH_RADIUS)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(Grip::Move, |(handle, _)| Grip::Resize(handle))
}

/// The arrows that point the way a handle moves on screen, to the nearest
/// eighth of a turn. The annotation and the view can both be rotated.
fn resize_cursor(placed: &Placed, frame: Frame, [x, y]: Handle) -> CursorStyle {
    let center = placed.window(frame.at([0., 0.]));
    let unit = |handle| {
        let to = placed.window(frame.at(handle));
        (to - center) * (1. / distance(to, center).max(f32::EPSILON))
    };
    let way = unit([1., 0.]) * x as f32 + unit([0., 1.]) * y as f32;
    crate::ui::handle::resize_cursor(f32::from(way.x), f32::from(way.y))
}

/// Use the same painted handle points for hit-testing and resizing.
#[expect(clippy::too_many_arguments)]
fn outline(
    window: &mut Window,
    doc: &Document,
    entity: &Entity,
    handles: bool,
    active_handle: Option<Handle>,
    dark: bool,
    keyboard_focused: bool,
    #[cfg(test)] drawn_handles: &std::cell::RefCell<Vec<[f64; 2]>>,
    cx: &gpui::App,
) {
    let number = entity.page_index as usize + 1;
    let clips = doc.text.painted_bounds(number);
    if clips.is_empty() {
        return;
    }
    if entity.kind == Kind::Note {
        if let Some(center) = doc.note_pin_center(entity) {
            if !doc.text.painted_contains(number, center) {
                return;
            }
            let radius = crate::ui::tokens::NOTE_ANCHOR_SIZE * 0.5;
            let outer_radius = if keyboard_focused {
                radius + 3.0
            } else {
                radius + 1.0
            };
            let pin_bounds = Bounds::centered_at(
                center,
                gpui::size(px(outer_radius * 2.0), px(outer_radius * 2.0)),
            );
            let note_theme =
                crate::shell::theme::Theme::note(dark, kinds::rgb(entity.fields.get("color")));
            let circle: Vec<Point<Pixels>> = (0..24)
                .map(|i| {
                    let angle = std::f32::consts::TAU * i as f32 / 24.0;
                    point(
                        center.x + px(angle.cos() * radius),
                        center.y + px(angle.sin() * radius),
                    )
                })
                .collect();
            let ring = keyboard_focused.then(|| {
                let ring_radius = radius + 2.0;
                (0..24)
                    .map(|i| {
                        let angle = std::f32::consts::TAU * i as f32 / 24.0;
                        point(
                            center.x + px(angle.cos() * ring_radius),
                            center.y + px(angle.sin() * ring_radius),
                        )
                    })
                    .collect::<Vec<Point<Pixels>>>()
            });
            for &clip in clips {
                if !clip.intersects(&pin_bounds) {
                    continue;
                }
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    // Match Stable `.pdf-annotation-editor-note.is-selected`: richer fill and
                    // border in the note's own colour, with a focus ring only on keyboard focus.
                    fill(window, &circle, note_theme.pin_selected_bg.opacity(0.92));
                    stroke_path(
                        window,
                        &circle,
                        1.5,
                        true,
                        note_theme.pin_selected_border.opacity(0.92),
                    );
                    let _ = window.paint_svg(
                        Bounds::centered_at(center, gpui::size(px(10.), px(10.))),
                        "ph:chat-circle-text".into(),
                        None,
                        gpui::TransformationMatrix::default(),
                        note_theme.pin_fg.opacity(0.92),
                        cx,
                    );
                    if let Some(ring) = &ring {
                        stroke_path(window, ring, 2.0, true, selection_color());
                    }
                });
            }
        }
        return;
    }
    let Some(placed) = Placed::of(doc, entity) else {
        return;
    };
    let Some(frame) = Frame::of(entity, placed.page) else {
        return;
    };
    let corners = frame_corners(&placed, frame);
    let frame_bounds = placement::enclosing(corners);
    if !clips.iter().any(|clip| clip.intersects(&frame_bounds)) {
        return;
    }
    let partial = doc.text.partial_painted_bounds(number);
    if let Some(partial) = partial {
        for &clip in partial {
            if !clip.intersects(&frame_bounds) {
                continue;
            }
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                let mut path = PathBuilder::stroke(px(SELECTION_OUTLINE_WIDTH));
                path.add_polygon(&corners, true);
                if let Ok(path) = path.build() {
                    window.paint_path(path, selection_color());
                }
            });
        }
    } else {
        let mut path = PathBuilder::stroke(px(SELECTION_OUTLINE_WIDTH));
        path.add_polygon(&corners, true);
        if let Ok(path) = path.build() {
            window.paint_path(path, selection_color());
        }
    }
    if handles && kinds::resizable(entity) {
        let handle_border = selection_color();
        let mouse = window.mouse_position();
        let centers = painted_resize_handles(doc, entity, &placed, frame);
        if centers.is_empty() {
            return;
        }
        let hovered_now = centers.iter().position(|(handle, center)| {
            active_handle == Some(*handle) || crate::ui::handle::hits(*center, mouse)
        });
        for (index, (_handle, center)) in centers.iter().enumerate() {
            let hovered = hovered_now == Some(index);
            if let Some(partial) = partial {
                if let Some(&clip) = partial.iter().find(|band| band.contains(center)) {
                    #[cfg(test)]
                    drawn_handles.borrow_mut().push(*_handle);
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        crate::ui::handle::paint(window, *center, handle_border, hovered);
                    });
                }
            } else {
                #[cfg(test)]
                drawn_handles.borrow_mut().push(*_handle);
                crate::ui::handle::paint(window, *center, handle_border, hovered);
            }
        }
        if active_handle.is_none() {
            let watch: Vec<Point<Pixels>> = centers.into_iter().map(|(_, c)| c).collect();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, _| {
                if phase == gpui::DispatchPhase::Capture {
                    let next = watch
                        .iter()
                        .position(|c| crate::ui::handle::hits(*c, event.position));
                    if next != hovered_now {
                        window.refresh();
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nudge_is_one_point_of_the_turned_page() {
        let page = PageBox {
            view_box: [0., 0., 200., 400.],
            rotation: 90,
            user_unit: 1.,
        };
        assert_eq!(nudge(page, "right", false), Some((1. / 400., 0.)));
        assert_eq!(nudge(page, "down", true), Some((0., 10. / 200.)));
        assert_eq!(nudge(page, "pageup", false), None);
    }

    #[test]
    fn imported_polygons_close_and_fill_and_lines_honor_both_open_and_closed_arrowheads() {
        let make = |fields: Value| -> Entity {
            serde_json::from_value(json!({
                "kind": "shape",
                "identity": {"id": "s1"},
                "pageIndex": 0,
                "revision": 1,
                "persistedRevision": 1,
                "deleted": false,
            }))
            .map(|mut entity: Entity| {
                entity.fields = fields.as_object().unwrap().clone();
                entity
            })
            .unwrap()
        };

        let polygon = make(json!({
            "tool": "draw",
            "pdfSubtype": "Polygon",
            "fill": "#22c55e",
            "strokes": [[{"x": 0.1, "y": 0.1}, {"x": 0.3, "y": 0.1}, {"x": 0.2, "y": 0.3}]],
        }));
        let polyline = make(json!({
            "tool": "draw",
            "pdfSubtype": "PolyLine",
            "strokes": [[{"x": 0.1, "y": 0.1}, {"x": 0.3, "y": 0.1}, {"x": 0.2, "y": 0.3}]],
        }));
        let ink = make(json!({"tool": "draw"}));
        let rect = make(json!({"tool": "rectangle"}));
        let circle = make(json!({"tool": "circle"}));
        assert!(shape_is_closed(&polygon));
        assert!(shape_is_closed(&rect));
        assert!(shape_is_closed(&circle));
        assert!(!shape_is_closed(&polyline));
        assert!(!shape_is_closed(&ink));
        assert!(is_ink(&ink));
        assert!(!is_ink(&polygon) && !is_ink(&polyline) && !is_ink(&rect));

        let a = point(px(100.0), px(200.0));
        let b = point(px(300.0), px(200.0));

        // Open arrow at start, closed arrow at end.
        let both = make(json!({
            "tool": "line",
            "lineStartStyle": "openArrow",
            "lineEndStyle": "closedArrow",
        }));
        let heads = line_arrowheads(&both, a, b, 2.0);
        assert_eq!(heads.len(), 2);
        assert_eq!(heads[0].0, ArrowKind::Open);
        assert_eq!(heads[0].1[1], a);
        assert!(heads[0].1[0].x > a.x && heads[0].1[2].x > a.x);
        assert_eq!(heads[1].0, ArrowKind::Closed);
        assert_eq!(heads[1].1[1], b);
        assert!(heads[1].1[0].x < b.x && heads[1].1[2].x < b.x);

        // Open arrow only on an `arrow` tool must stay Open, not Closed.
        let open_end = make(json!({
            "tool": "arrow",
            "lineStartStyle": "none",
            "lineEndStyle": "openArrow",
        }));
        let heads = line_arrowheads(&open_end, a, b, 2.0);
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].0, ArrowKind::Open);
        assert_eq!(heads[0].1[1], b);

        // Default `arrow` without explicit `lineEndStyle` draws a single Closed end arrow.
        let default_arrow = make(json!({"tool": "arrow"}));
        let heads = line_arrowheads(&default_arrow, a, b, 2.0);
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].0, ArrowKind::Closed);
        assert_eq!(heads[0].1[1], b);

        // Plain line with no arrow styles draws zero arrowheads.
        let plain_line = make(json!({"tool": "line"}));
        assert!(line_arrowheads(&plain_line, a, b, 2.0).is_empty());
    }

    #[test]
    fn an_ink_dot_is_painted_as_wide_as_the_pen_at_every_zoom() {
        let at = point(px(100.), px(200.));
        for length in [0., 0.001, 0.02, 0.12, 1.3] {
            let points = [at, at + point(px(length), px(0.))];
            let points = if length == 0. { &points[..1] } else { &points };
            // The outline is private; its debug text holds every coordinate, x near 100, y near 200.
            let outline = format!("{:?}", ink_outline(points, 6.).unwrap());
            let numbers = outline
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .filter_map(|number| number.parse::<f32>().ok());
            let (xs, ys): (Vec<f32>, Vec<f32>) =
                numbers.filter(|n| *n > 50.).partition(|n| *n < 150.);
            let extent = |values: Vec<f32>| {
                values.iter().copied().fold(f32::MIN, f32::max)
                    - values.iter().copied().fold(f32::MAX, f32::min)
            };
            let (wide, high) = (extent(xs), extent(ys));
            assert!((high - 6.).abs() < 0.2, "{length}: {high} high");
            assert!((wide - 6. - length).abs() < 0.3, "{length}: {wide} wide");
        }
        assert!(ink_outline(&[], 6.).is_none());
    }
}
