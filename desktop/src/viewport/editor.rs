//! The reader owns the open cards, one active editor and one pending user action; its document's edits belong to the
//! shared document every linked view shows (M14). Only the real engine decides if a FreeText appearance
//! can be saved.
mod label;
mod note;
#[cfg(test)]
thread_local! {
    static CHOICE_GATE: std::cell::RefCell<Option<futures::channel::oneshot::Receiver<()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn take_choice_gate() -> Option<futures::channel::oneshot::Receiver<()>> {
    CHOICE_GATE.with(|cell| cell.borrow_mut().take())
}

#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod step_tests;
use super::{Document, Error, PageBox, PilotEdit, Viewer};
use crate::{
    field::Field,
    jobs::files,
    pilot_edit::{AnnotationEdit, NoteDraft, StepTicket},
    shell::{
        catalog::{Command, NoticeText},
        commands::{Action, Origin},
        settings::{PreferenceEdit, Settings},
        theme::Theme,
    },
    store::witness::{self, file_witness, is_approved},
    workspace::document::{SaveFailure, SaveIntent, SaveKind},
};
use gpui::{Context, Entity, Focusable, Pixels, Point, Size, Window, prelude::*, px};
use label::Label;
use serde_json::json;
use std::collections::HashMap;

type AfterNote = Box<dyn FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>)>;

enum FinishNote {
    Commit,
    DeleteComment,
    Leave,
    Then(AfterNote),
    /// Flush the draft's text into the document history without closing the
    /// note or label window, keeping caret, selection and focus, then run Save.
    KeepOpenThen(AfterNote),
    /// The same flush for a view that is being left. It joins the latest history and never takes
    /// the focus back.
    Share,
}

struct Draft {
    field: Entity<Field>,
    _changes: gpui::Subscription,
    focus: Option<gpui::Subscription>,
    blur: Option<gpui::Subscription>,
    note: NoteDraft,
    window: note::Position,
    /// Top ledger entry key for this writing session, so repeated Saves and
    /// closing the note coalesce into one Undo step.
    session_undo_key: Option<u64>,
    /// Whether this draft's entity has existed in document history (either
    /// opened from an existing annotation or committed by an in-session Save).
    in_history: bool,
}

/// A creation tool armed for the next press on a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tool {
    /// A sticky note (`quick-note`, Electron's note tool).
    Note,
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
    /// A FreeText label.
    Text,
    /// Freehand ink.
    Draw,
    /// A shape drawn by dragging.
    Shape(super::figures::Figure),
}

impl Tool {
    pub(super) fn markup(self) -> bool {
        matches!(
            self,
            Self::Highlight | Self::Underline | Self::StrikeOut | Self::Squiggly
        )
    }

    pub(super) fn cursor(self) -> gpui::CursorStyle {
        if self == Self::Text || self.markup() {
            gpui::CursorStyle::IBeam
        } else {
            gpui::CursorStyle::Crosshair
        }
    }

    pub(super) fn action(self) -> Action {
        match self {
            Self::Note => Action::Reader(Command::QuickNote),
            Self::Highlight => Action::Highlight,
            Self::Underline => Action::Underline,
            Self::StrikeOut => Action::StrikeOut,
            Self::Squiggly => Action::Squiggly,
            Self::Text => Action::TextBox,
            Self::Draw => Action::Draw,
            Self::Shape(figure) => figure.action(),
        }
    }
}

/// A freehand stroke being drawn, in marker space of its page. As in the predecessor
/// (`extendInkStrokes`, after Chromium's PDF ink), samples off the page draw nothing: leaving the
/// page ends the current path at the edge crossing and coming back starts a new one, all in one
/// ink annotation.
pub(super) struct Stroke {
    pub page_index: u32,
    pub paths: Vec<Vec<[f64; 2]>>,
    /// The pointer's last position, unclamped; none while the page is not laid out, so no crossing
    /// is known and nothing joins the samples on either side.
    last: Option<[f64; 2]>,
}

impl Stroke {
    fn new(page_index: u32, point: [f64; 2]) -> Self {
        Self {
            page_index,
            paths: vec![vec![point]],
            last: Some(point),
        }
    }

    /// The pointer at `point`, or nowhere on the page while the page is not laid out.
    pub(super) fn extend(&mut self, point: Option<[f64; 2]>, page_pixels: [f64; 2]) {
        let previous = std::mem::replace(&mut self.last, point);
        let Some(current) = point else {
            return;
        };
        let was_inside = previous.is_some_and(inside);
        match (was_inside, inside(current)) {
            (true, true) => {
                let path = self.paths.last_mut().expect("a stroke has a path");
                let last = *path.last().expect("a path has a point");
                let (dx, dy) = (current[0] - last[0], current[1] - last[1]);
                // Keep the old subpixel sampling at low zoom, but never
                // discard a movement that is already a logical pixel on screen.
                if dx.hypot(dy) >= 0.0015 || (dx * page_pixels[0]).hypot(dy * page_pixels[1]) >= 1.0
                {
                    path.push(current);
                }
            }
            (true, false) => {
                let crossing = edge_crossing(previous.unwrap(), current);
                let path = self.paths.last_mut().expect("a stroke has a path");
                if path.last() != Some(&crossing) {
                    path.push(crossing);
                }
            }
            (false, true) => {
                let mut path = Vec::new();
                if let Some(outside) = previous {
                    path.push(edge_crossing(current, outside));
                }
                if path.last() != Some(&current) {
                    path.push(current);
                }
                self.paths.push(path);
            }
            (false, false) => {}
        }
    }

    /// The paths that draw something. A page exit can leave a single point, which draws nothing;
    /// a tap or a tiny movement is nothing but single points and becomes a dot.
    pub(super) fn finish(mut self) -> Vec<Vec<[f64; 2]>> {
        if self.paths.iter().all(|path| path.len() < 2) {
            self.paths.truncate(1);
            let path = &mut self.paths[0];
            let [x, y] = path[0];
            // Round line ends draw the dot; the step only gives the path a direction.
            path.push([if x < 0.5 { x + DOT } else { x - DOT }, y]);
        }
        self.paths.retain(|path| path.len() >= 2);
        self.paths
    }
}

/// How long the path of a dot is, in marker space: far below any pen width.
const DOT: f64 = 0.0002;

fn inside([x, y]: [f64; 2]) -> bool {
    (0. ..=1.).contains(&x) && (0. ..=1.).contains(&y)
}

/// Where the segment from a point on the page to one off it crosses the page edge. Marker space
/// is an affine image of the page, so the crossing lies on the segment the pointer drew.
fn edge_crossing(inside: [f64; 2], outside: [f64; 2]) -> [f64; 2] {
    let t = |from: f64, to: f64| {
        let d = to - from;
        if d > 0. {
            (1. - from) / d
        } else if d < 0. {
            -from / d
        } else {
            f64::INFINITY
        }
    };
    let t = t(inside[0], outside[0])
        .min(t(inside[1], outside[1]))
        .min(1.);
    [0, 1].map(|i| (inside[i] + t * (outside[i] - inside[i])).clamp(0., 1.))
}

/// The predecessor's colour swatches (`ANNOTATION_COLOR_SWATCHES`).
pub(super) const SWATCHES: [&str; 9] = [
    "#111827", "#ef4444", "#f59e0b", "#ffd400", "#22c55e", "#06b6d4", "#3b82f6", "#8b5cf6",
    "#ec4899",
];

/// The text key of the name of an offered colour: a swatch above or a bookmark preset.
/// Any other colour has no name and is shown by its code.
pub(super) fn color_name(hex: &str) -> Option<&'static str> {
    Some(match hex {
        "#111827" | "#1f2937" => "annotationProperties.picker.colors.black",
        "#ef4444" | "#b91c1c" => "annotationProperties.picker.colors.red",
        "#f59e0b" | "#c2410c" => "annotationProperties.picker.colors.orange",
        "#ffd400" => "annotationProperties.picker.colors.yellow",
        "#22c55e" | "#047857" => "annotationProperties.picker.colors.green",
        "#06b6d4" => "annotationProperties.picker.colors.cyan",
        "#3b82f6" | "#1d4ed8" => "annotationProperties.picker.colors.blue",
        "#8b5cf6" | "#7c3aed" => "annotationProperties.picker.colors.purple",
        "#ec4899" => "annotationProperties.picker.colors.pink",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusyKind {
    /// On a worker: a Save / Save As publish (`SharedDocument::saving`), or before it the look at the picked file.
    Saving,
    /// Finishing a text label on a worker.
    Other,
    /// A system file dialog is open (Save As or Insert Image).
    Picker,
}

/// An Assistant's Save, Save As or Repair settles on this request's own publication: the tab can be clean
/// before it, and another pane can save the document meanwhile.
pub(super) struct SaveReceipt {
    pub(super) turn: crate::assistant::scope::Turn,
    answer: super::agent::Answer,
    /// The answer when it is dropped, as nothing was published.
    unfinished: &'static str,
}

impl SaveReceipt {
    pub(super) fn new(unfinished: &'static str) -> (Self, super::agent::Wait) {
        let (answer, wait) = super::agent::later(crate::assistant::limits::SAVE_TIMEOUT);
        let turn = Default::default();
        (
            Self {
                answer,
                unfinished,
                turn,
            },
            wait,
        )
    }

    pub(super) fn stale(&self, viewer: &Viewer, cx: &gpui::App) -> bool {
        if viewer.agent_current(&self.turn, cx) {
            return false;
        }
        self.answer.finish_if_pending(Err(
            "The turn or document changed. Read it again before saving.".into(),
        ));
        true
    }

    /// Called directly after our own inline or note commit, never after a waiting dialog.
    pub(super) fn prepared(&mut self, viewer: &Viewer, cx: &gpui::App) {
        let tab = viewer.agent_tab(cx);
        self.turn
            .prepared(&viewer.tab.id, tab.instance, tab.content);
    }

    pub(super) fn finish(self, result: Result<serde_json::Value, String>) {
        self.answer.send(result);
    }
}

impl Drop for SaveReceipt {
    fn drop(&mut self) {
        self.answer.finish_if_pending(Err(self.unfinished.into()));
    }
}

/// How often a pen touched a page in this run of the app. Never stored: after a restart, or without
/// a tablet, Pen tablet mode takes no tool from the mouse.
#[derive(Clone, Copy, Default, PartialEq, PartialOrd)]
struct PenTouches(u64);

impl gpui::Global for PenTouches {}

fn pen_touches(cx: &gpui::App) -> PenTouches {
    cx.try_global().copied().unwrap_or_default()
}

#[derive(Default)]
pub(super) struct Editor {
    pub(super) announce_saved: bool,
    pub(super) sliders: Vec<super::styles::ToolSlider>,
    pub(super) style_numbers: Vec<super::styles::StyleNumberField>,
    pub(super) color_popover: Option<gpui::Entity<crate::ui::Popover>>,
    pub(super) fill_popover: Option<gpui::Entity<crate::ui::Popover>>,
    pub(super) color_trigger_focus: Option<gpui::FocusHandle>,
    pub(super) fill_trigger_focus: Option<gpui::FocusHandle>,
    pub(super) style_entry: Option<super::styles::StyleEntry>,
    pub(super) tool: Option<Tool>,
    /// The Hand was on when the tool was armed; it comes back when the tool ends, or the picture
    /// placed after it.
    pub(super) hand_before: bool,
    /// The pen touches counted when the mouse last chose a tool (`Viewer::tool_for`).
    mouse_chose_at: PenTouches,
    /// The mouse or the pen, whichever last moved over the window.
    in_hand: evb_pointer::Source,
    /// The device that started the current annotation gesture.
    pub(super) pointer: evb_pointer::Source,
    pub(super) pen_hover: Option<(Point<Pixels>, evb_pointer::Source)>,
    pub(super) eraser: Option<super::annotations::Eraser>,
    pub(super) stroke: Option<Stroke>,
    /// A figure being dragged out with a shape tool.
    pub(super) sketch: Option<super::figures::Sketch>,
    /// The text tool is sizing a box. Its field opens on release.
    placing: Option<Label>,
    /// An image being placed is local to this view until Apply.
    pub(super) image: Option<crate::history::annotations::Entity>,
    pub(super) picture_lease: Option<std::sync::Arc<()>>,
    pub(super) picture_left: bool,
    active: Option<gpui::EntityId>,
    cards: Vec<Draft>,
    note_placements: HashMap<String, (Point<f32>, Option<Size<Pixels>>)>,
    busy: Option<BusyKind>,
    notice: Option<NoticeText>,
    refused_label: Option<gpui::EntityId>,
    notice_warning: bool,
    /// The failed Save that `notice` tells of.
    failed: Option<SaveFailure>,
    /// The last choice in this view where a copy goes (`SharedDocument::admit_copy`).
    copy_choice: Option<u64>,
    /// The last Save from this view left out recovered metadata. Its notice stands beside `notice`,
    /// which tells how that Save went otherwise.
    pub(super) recovered_left: bool,
    /// Technical reason for the current error notice, shown in toast Details.
    detail: Option<String>,
    /// In selection order. The last member is focused for Enter and the sidebar.
    pub(super) selected: Vec<String>,
    /// A pointer carrying the selected annotation.
    pub(super) carry: Option<super::annotations::Carry>,
    /// Stable's `PdfNoteTooltip` hover/focus state for sticky-note markers.
    pub(super) note_tooltip: note::NoteTooltip,
    #[cfg(test)]
    pub(super) last_publish_target: Option<Option<std::path::PathBuf>>,
}

impl Editor {
    pub(super) fn annotation_button(&self) -> Option<gpui::MouseButton> {
        if let Some(eraser) = &self.eraser {
            return Some(eraser.button);
        }
        (self.drawing() || self.carry.is_some()).then_some(gpui::MouseButton::Left)
    }

    /// Only the initiating device can report capture loss with a buttonless move.
    pub(super) fn foreign_annotation_event(
        &self,
        source: evb_pointer::Source,
        button: Option<gpui::MouseButton>,
    ) -> bool {
        self.annotation_button().is_some_and(|held| {
            source != self.pointer || button.is_some_and(|button| button != held)
        })
    }

    pub(super) fn pen_down(&self) -> bool {
        matches!(
            self.pointer,
            evb_pointer::Source::Pen | evb_pointer::Source::Eraser
        ) && self.annotation_button().is_some()
    }

    pub(super) fn composing(&self) -> bool {
        !self.cards.is_empty()
    }

    pub(super) fn composing_sticky_note(&self) -> bool {
        self.active().is_some_and(|draft| draft.note.sticky_note())
    }

    pub(super) fn release_moved_note(
        &mut self,
        tab: &str,
        shared: &crate::workspace::document::SharedDocument,
    ) {
        self.cards
            .retain(|d| shared.note_owner(d.note.id()).is_none_or(|t| t == tab));
        self.active = self.active().map(Draft::id);
    }

    pub(super) fn follow_page_targets(
        &mut self,
        before: &PilotEdit,
        after: Option<&PilotEdit>,
        map: Option<&crate::history::pages::PageMap>,
    ) {
        let kept = |id: &String| {
            map.is_some()
                && before
                    .get(id)
                    .zip(after.and_then(|a| a.get(id)))
                    .is_some_and(|(old, new)| new.follows(old, map))
        };
        self.selected.retain(kept);
        self.note_placements.retain(|id, _| kept(id));
    }

    pub(super) fn reset_tools(&mut self) {
        if !self.busy() && !self.composing() && self.picture_lease.is_none() {
            *self = Self::default();
        }
    }

    pub(super) fn disarm(&mut self) {
        if !self.busy() {
            self.tool = None;
            self.hand_before = false;
            self.feedback_key("");
        }
    }

    pub(super) fn select(&mut self, id: Option<String>) {
        if id.is_none() {
            self.carry = None;
        }
        self.selected.clear();
        self.selected.extend(id);
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.selected.last().map(String::as_str)
    }

    pub(super) fn toggle(&mut self, id: String) {
        if let Some(index) = self.selected.iter().position(|other| *other == id) {
            self.selected.remove(index);
        } else {
            self.selected.push(id);
        }
    }

    pub(super) fn feedback_state(&self) -> Option<&NoticeText> {
        self.notice.as_ref()
    }
    pub(super) fn feedback_detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
    pub(super) fn feedback_persistent_warning(&self) -> bool {
        self.notice_warning
    }
    pub(super) fn notice_json(&self) -> serde_json::Value {
        self.notice.as_ref().map_or(
            serde_json::Value::Null,
            |notice| json!({"key":notice.key()}),
        )
    }
    pub(super) fn feedback_key(&mut self, key: &'static str) {
        self.notice = (!key.is_empty()).then_some(NoticeText::Key(key));
        self.refused_label = None;
        self.detail = None;
        self.notice_warning = false;
        self.failed = None;
    }
    pub(super) fn feedback_key_with_detail(&mut self, key: &'static str, detail: String) {
        self.feedback_notice(NoticeText::Key(key), Some(detail), false);
    }
    /// A page operation that failed: the document is as it was before it.
    /// `file` is the one among several that could not be read.
    pub(super) fn feedback_unchanged(
        &mut self,
        key: &'static str,
        detail: Option<String>,
        file: Option<String>,
    ) {
        self.feedback_notice(NoticeText::Unchanged(key, file), detail, false);
    }
    pub(super) fn feedback_error(&mut self, fallback: &'static str, error: &Error) {
        self.feedback_refused(NoticeText::from_error(error, fallback), error);
    }
    fn feedback_refused(&mut self, notice: NoticeText, error: &Error) {
        let detail = format!("[{}] {}", error.code, error.message);
        crate::app_log::error(&detail);
        let persistent_warning = matches!(
            error.user_reason.as_ref(),
            Some(
                crate::engine::UserReason::PictureKept
                    | crate::engine::UserReason::PictureUnwritable { .. }
                    | crate::engine::UserReason::TextBoxMoved
                    | crate::engine::UserReason::FreeTextDraftKept
                    | crate::engine::UserReason::PictureLost(_)
                    | crate::engine::UserReason::SignedOriginal
                    | crate::engine::UserReason::ChangeUncertain
            )
        );
        self.feedback_notice(notice, Some(detail), persistent_warning);
    }
    fn feedback_notice(
        &mut self,
        notice: NoticeText,
        detail: Option<String>,
        persistent_warning: bool,
    ) {
        self.notice = Some(notice);
        self.refused_label = None;
        self.detail = detail.filter(|s| !s.trim().is_empty());
        self.notice_warning = persistent_warning;
        self.failed = None;
    }

    /// Whether the notice tells of a copy that could not be made.
    pub(super) fn is_copy_refused(&self) -> bool {
        (self.failed).is_some_and(|failed| failed.kind == SaveKind::NewCopy)
    }

    /// A freehand stroke is being drawn. The wheel and a pinch leave the page still under it; a figure or a text
    /// box follows a scroll, so it can reach past the window.
    pub(super) fn inking(&self) -> bool {
        self.stroke.is_some()
    }

    /// A tool is dragging out a stroke, a figure or a text box.
    pub(super) fn drawing(&self) -> bool {
        self.stroke.is_some() || self.sketch.is_some() || self.placing.is_some()
    }

    /// An open note, label or picture that a command or leaving finishes first (`finish_note`).
    pub(super) fn editing(&self) -> bool {
        self.composing() || self.image.is_some()
    }

    /// A job (Save, FreeText worker, file picker) is running.
    /// An open note, label or picture never blocks other commands.
    pub(super) fn picture_pending(&self) -> bool {
        self.picture_lease.is_some() && self.image.is_none()
    }

    pub(super) fn busy(&self) -> bool {
        self.busy.is_some() || self.picture_pending()
    }

    /// Busy for a local operation other than an in-flight `publish` Save (e.g.
    /// shaping a committed FreeText label or an open native Save As picker).
    pub(super) fn busy_non_save(&self) -> bool {
        self.picture_pending() || matches!(self.busy, Some(BusyKind::Other | BusyKind::Picker))
    }

    pub(super) fn picking(&self) -> bool {
        self.busy == Some(BusyKind::Picker)
    }

    /// The picture lease still blocks commands after the picker closes; only
    /// the existing picker state suppresses the visual busy delay.
    pub(super) fn set_picture_picker(&mut self, picking: bool) {
        debug_assert!(self.picture_pending());
        self.busy = picking.then_some(BusyKind::Picker);
    }

    #[cfg(test)]
    pub(super) fn set_busy_for_test(&mut self, busy: bool) {
        self.busy = busy.then_some(BusyKind::Other);
    }

    pub(super) fn snapshots<'a>(
        &'a self,
        cx: &'a gpui::App,
    ) -> impl Iterator<Item = NoteDraft> + 'a {
        self.cards.iter().map(|d| d.snapshot(cx))
    }

    /// Transfer and recovery both focus the last field restored.
    fn restore_order(&self) -> impl Iterator<Item = &Draft> {
        self.cards
            .iter()
            .filter(|d| Some(d.id()) != self.active)
            .chain(self.active())
    }

    pub(super) fn transfer_notes(&self, cx: &gpui::App) -> (Vec<NoteDraft>, Vec<Entity<Field>>) {
        self.restore_order()
            .map(|d| (d.snapshot(cx), d.field.clone()))
            .unzip()
    }

    fn foreground(&mut self, draft: Draft) {
        self.active = Some(draft.id());
        self.cards.push(draft);
    }

    fn active(&self) -> Option<&Draft> {
        self.cards.iter().find(|d| Some(d.id()) == self.active)
    }

    fn active_mut(&mut self) -> Option<&mut Draft> {
        self.cards.iter_mut().find(|d| Some(d.id()) == self.active)
    }

    fn take_active(&mut self) -> Option<Draft> {
        let id = self.active.take()?;
        let index = self.cards.iter().position(|d| d.id() == id)?;
        Some(self.cards.remove(index))
    }

    pub(super) fn raise_card(&mut self, id: &str) -> bool {
        let Some(d) = self.cards.iter().find(|d| d.note.id() == id) else {
            return false;
        };
        self.active = Some(d.id());
        true
    }

    pub(super) fn note_draft(&self, cx: &gpui::App) -> Option<NoteDraft> {
        self.active().map(|d| d.snapshot(cx))
    }

    pub(super) fn draft_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        self.active().map(|draft| draft.field.focus_handle(cx))
    }

    pub(super) fn restore_note(
        &mut self,
        note: NoteDraft,
        moved: Option<Entity<Field>>,
        cx: &mut Context<Viewer>,
    ) {
        let Some(card) = self.cards.iter().find(|d| d.note.id() == note.id()) else {
            return self.foreground(Draft::new(note, moved, cx));
        };
        self.active = Some(card.id());
        if note.worth_recovering() {
            card.field
                .update(cx, |f, cx| f.restore_draft_text(&note.text, cx));
        }
    }
}

impl Draft {
    fn id(&self) -> gpui::EntityId {
        self.field.entity_id()
    }
    fn snapshot(&self, cx: &gpui::App) -> NoteDraft {
        let mut note = self.note.clone();
        note.text = self.field.read(cx).text().to_owned();
        note
    }
    fn new(mut note: NoteDraft, moved: Option<Entity<Field>>, cx: &mut Context<Viewer>) -> Self {
        let field = if let Some(field) = moved {
            field.update(cx, |f, _| f.end_undo_step());
            field
        } else {
            let key = if note.sticky_note() {
                "annotations.popUpNoteLabel"
            } else {
                "annotations.text"
            };
            let label = cx.global::<Settings>().active.strings.text(key).to_owned();
            cx.new(|cx| {
                let mut field = Field::note(&note.text, label, cx);
                field.local_history = note.sticky_note();
                field
            })
        };
        note.text = String::new();
        let changes = cx.observe(&field, |viewer, _, cx| {
            viewer.sync_note(cx);
            cx.notify();
        });
        Self {
            field,
            note,
            focus: None,
            blur: None,
            window: note::Position::default(),
            session_undo_key: None,
            in_history: false,
            _changes: changes,
        }
    }
}

/// A short digest of a draft's text for the diagnostic log, which never holds the text itself.
fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Viewer {
    /// Editing starts once the bytes' annotations are in the history, and waits while a page
    /// operation runs (M18).
    pub(super) fn editable(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(PilotEdit::editable)
    }

    /// Whether an edit may start once a page operation that runs has ended.
    pub(super) fn can_edit_after_paging(&self, cx: &gpui::App) -> bool {
        self.editable()
            || self.shared().is_some_and(|shared| {
                let shared = shared.read(cx);
                shared.paging() && shared.edits.as_ref().is_some_and(PilotEdit::ready)
            })
    }

    pub(super) fn can_annotate(&self) -> bool {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .is_some_and(PilotEdit::can_annotate)
    }

    pub(super) fn edit_snapshot(&self) -> Option<(&Document, PilotEdit)> {
        let document = self.document.as_ref()?;
        Some((document, document.edits.clone()?))
    }

    /// Markup, ink and shapes inherit the workspace colour until the tool gets its own.
    pub(super) fn tool_style<'a>(&self, action: Action, cx: &'a gpui::App) -> (&'a str, f64) {
        let prefs = &cx.global::<Settings>().active;
        let styles = &prefs.annotation_styles;
        let (color, opacity) = match action {
            Action::Highlight => (&styles.highlight_color, styles.highlight_opacity),
            Action::Underline => (&styles.underline_color, styles.underline_opacity),
            Action::StrikeOut => (&styles.strikethrough_color, styles.strikethrough_opacity),
            Action::Squiggly => (&styles.squiggly_color, styles.squiggly_opacity),
            Action::Draw => (&styles.ink_color, styles.ink_opacity),
            Action::TextBox => return (&styles.text_color, 1.),
            Action::Rectangle | Action::Circle | Action::Line | Action::Arrow => {
                (&styles.shape_color, styles.shape_opacity)
            }
            _ => return (&styles.note_color, 1.),
        };
        (
            color.as_deref().unwrap_or(&prefs.default_annotation_color),
            opacity,
        )
    }

    pub(super) fn editor_busy(&self, cx: &gpui::App) -> bool {
        self.editor.busy() || self.shared().is_some_and(|shared| shared.read(cx).saving)
    }

    pub(super) fn current_color<'a>(&'a self, cx: &'a gpui::App) -> Option<&'a str> {
        if let Some(note) = self.editor.selected_label() {
            return note.label_field("color")?.as_str();
        }
        if let Some(draft) = self.editor.active()
            && self.editor.selected() == Some(draft.note.id())
        {
            return draft.note.annotation().fields.get("color")?.as_str();
        }
        let tool = self.tool_in_hand(cx);
        if tool.is_some() || self.editor.selected.is_empty() {
            return Some(match tool {
                Some(tool) => self.tool_style(tool.action(), cx).0,
                None => &cx.global::<Settings>().active.default_annotation_color,
            });
        }
        let edits = self.document.as_ref()?.edits.as_ref()?;
        let mut colors = self.editor.selected.iter().map(|id| {
            let entry = edits.get(id)?;
            let field = if entry.kind == crate::history::annotations::Kind::Shape {
                "strokeColor"
            } else {
                "color"
            };
            entry.fields.get(field)?.as_str()
        });
        let first = colors.next()??;
        colors.all(|color| color == Some(first)).then_some(first)
    }

    /// Recolour this selection, set the armed tool's colour, or set the default for unarmed markup.
    /// Returns whether the colour change was accepted.
    pub(super) fn pick_color(&mut self, color: &str, cx: &mut Context<Self>) -> bool {
        if self
            .editor
            .sticky_draft()
            .is_some_and(|n| self.editor.selected() == Some(n.id()))
        {
            return self.recolor_sticky_draft(color, cx);
        }
        if self.editor.selected_label().is_some() {
            return self.restyle_label("color", json!(color), cx);
        }
        if self.editor_busy(cx) {
            return false;
        }
        let tool = self.tool_in_hand(cx);
        if tool.is_none() && self.editor.selected().is_some() {
            return self.recolor_annotations(&self.editor.selected.clone(), color, cx);
        }
        match tool {
            Some(tool) => {
                let mut styles = cx.global::<Settings>().active.annotation_styles.clone();
                match tool {
                    Tool::Note => styles.note_color = color.into(),
                    Tool::Highlight => styles.highlight_color = Some(color.into()),
                    Tool::Underline => styles.underline_color = Some(color.into()),
                    Tool::StrikeOut => styles.strikethrough_color = Some(color.into()),
                    Tool::Squiggly => styles.squiggly_color = Some(color.into()),
                    Tool::Text => styles.text_color = color.into(),
                    Tool::Draw | Tool::Shape(_) => {
                        styles.ink_color = Some(color.into());
                        styles.shape_color = Some(color.into());
                    }
                }
                Settings::set_annotation_styles(styles, cx);
            }
            None => {
                Settings::set_preference(PreferenceEdit::DefaultAnnotationColor(color.into()), cx)
            }
        }
        cx.notify();
        true
    }

    /// Recolour the given annotations, whichever tool is armed.
    /// Returns whether the colour change was accepted.
    pub(super) fn recolor_annotations(
        &mut self,
        ids: &[String],
        color: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor_busy(cx) {
            return false;
        }
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return false;
        };
        let applied = match edits.change_selection(
            ids.iter()
                .map(|id| (id.as_str(), AnnotationEdit::Color(color))),
        ) {
            Ok(true) => {
                self.commit_edits(edits, cx);
                self.record(json!({"event":"annotation-recolored","color":color}));
                true
            }
            Ok(false) => false,
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.update", &error);
                false
            }
        };
        cx.notify();
        applied
    }

    /// The edits after a change in this view: the shared document takes them, and every view shows them.
    pub(super) fn commit_edits(&mut self, edits: PilotEdit, cx: &mut Context<Self>) -> bool {
        self.commit_with_notes(edits, &[], cx)
    }

    fn commit_with_notes(
        &mut self,
        edits: PilotEdit,
        ids: &[String],
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(shared) = self.shared().cloned() {
            if !shared.update(cx, |shared, cx| shared.apply_edits(edits.clone(), ids, cx)) {
                cx.notify();
                return false;
            }
        } else if crate::application::update::sealed(cx) {
            cx.notify();
            return false;
        }
        // What the view shows changes: end any held zoom picture unless a live drag anchors it.
        if self.page_turn_hold.as_ref().is_some_and(|h| h.pressed) {
            self.last_complete_frame = None;
        } else {
            self.clear_page_turn_hold();
        }
        self.rested = false;
        if let Some(document) = &mut self.document {
            document.set_edits(edits);
        }
        true
    }

    pub(super) fn apply_armed_markup(&mut self, cx: &mut Context<Self>) {
        if let Some(tool) = self
            .tool_for(self.editor.pointer, cx)
            .filter(|tool| tool.markup())
            && self
                .document
                .as_ref()
                .is_some_and(|doc| doc.text.has_selection())
            && self.mark_selection(tool.action(), cx).is_some()
            && !self.keep_tool_active(tool, cx)
        {
            self.end_tool();
        }
    }

    pub(super) fn mark_selection(
        &mut self,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.editor.busy() {
            return None;
        }
        let subtype = match action {
            Action::Underline => "Underline",
            Action::StrikeOut => "StrikeOut",
            Action::Squiggly => "Squiggly",
            _ => "Highlight",
        };
        let (color, opacity) = self.tool_style(action, cx);
        let (doc, mut edits) = self.edit_snapshot()?;
        edits.set_author(Settings::author_name(cx));
        let selection = doc.text.selected();
        let pages: Vec<_> = selection
            .iter()
            .map(|(number, selected)| {
                let page = doc.pages[*number - 1];
                (*number as u32 - 1, page, selected.quads.as_slice())
            })
            .collect();
        // The places of the letters are known only for the pages near the view.
        let too_long = pages.is_empty() && doc.text.copied_pages().is_some_and(|(a, b)| a < b);
        let result = if too_long {
            Err(Error::new("selection-spans-pages", ""))
        } else {
            edits.markup_pages(subtype, &pages, color, opacity)
        };
        cx.notify();
        match result {
            Ok(id) => {
                if !self.commit_edits(edits, cx) {
                    return None;
                }
                self.document.as_mut().unwrap().text.clear();
                self.editor.feedback_key("");
                self.record(json!({"event":"highlight","subtype":subtype}));
                return Some(id);
            }
            Err(error) if error.code == "selection-spans-pages" => self
                .editor
                .feedback_key("errors.annotation.selectionSpansPages"),
            Err(error) if error.code == "selection-empty" => {
                self.editor.feedback_key("errors.annotation.create")
            }
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.create", &error),
        }
        None
    }

    pub(super) fn history(&mut self, redo: bool, cx: &mut Context<Self>) {
        self.step_history(redo, None, cx);
    }

    /// One Undo or Redo. The view stays where it is.
    pub(super) fn step_history(
        &mut self,
        redo: bool,
        turn: Option<crate::assistant::scope::Turn>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy()
            || turn
                .as_ref()
                .is_some_and(|turn| !self.agent_current(turn, cx))
        {
            return;
        }
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let by_agent = turn.is_some();
        use crate::history::ledger::Direction;
        let direction = if redo {
            Direction::Redo
        } else {
            Direction::Undo
        };
        let (note_open, picture_open) = self.shared().map_or((false, false), |shared| {
            let shared = shared.read(cx);
            (shared.has_open_note(), shared.has_open_picture())
        });
        use crate::pilot_edit::Step;
        match edits.begin_step(direction, note_open || picture_open) {
            Ok(Step::Done(true)) => {
                if !self.commit_edits(edits, cx) {
                    return;
                }
                if let Some(edits) = self
                    .document
                    .as_ref()
                    .and_then(|d| d.edits.as_ref())
                    .cloned()
                {
                    self.drop_missing(&edits);
                }
                self.stepped(redo, cx);
            }
            Ok(Step::Done(false)) => self.editor.feedback_key(""),
            Ok(Step::File(ticket)) => self.run_step(*ticket, redo, by_agent, cx),
            Err(error) if picture_open && !note_open && error.code == "note" => {
                self.editor.feedback_key("errors.annotation.finishPicture");
            }
            Err(error) => self.step_failed(&error),
        }
        cx.notify();
    }

    /// A step that changes the bytes reads whole files: the shared document runs it on a worker, and
    /// every view follows when it is done.
    fn run_step(&mut self, ticket: StepTicket, redo: bool, by_agent: bool, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return self.step_failed(&StepTicket::busy());
        };
        let task = match shared.update(cx, |shared, cx| {
            shared.run_step(
                ticket,
                by_agent.then(crate::pilot_edit::Commit::default),
                cx,
            )
        }) {
            Ok(task) => task,
            Err(error) => return self.step_failed(&error),
        };
        self.editor.feedback_key("");
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.shared() != Some(&shared) {
                    return;
                }
                match result {
                    Ok(()) => {
                        if let Some(edits) = shared.read(cx).edits.clone() {
                            viewer.rested = false;
                            if !viewer.note_waits_for_pages(cx) {
                                viewer.drop_missing(&edits);
                                if let Some(document) = &mut viewer.document {
                                    document.set_edits(edits);
                                }
                            }
                        }
                        viewer.stepped(redo, cx);
                    }
                    Err(error) => viewer.step_failed(&error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lets go of the annotations a step took away.
    fn drop_missing(&mut self, edits: &PilotEdit) {
        if self
            .editor
            .carry
            .as_ref()
            .is_some_and(|carry| edits.get(&carry.id).is_none())
        {
            self.take_carry();
        }
        self.editor.selected.retain(|id| edits.get(id).is_some());
    }

    fn stepped(&mut self, redo: bool, cx: &mut Context<Self>) {
        // A file step will reconcile the cards with the page map on reopen.
        if !self.note_waits_for_pages(cx) {
            self.follow_note_draft(None, cx);
        }
        self.editor.feedback_key("");
        self.record(json!({"event": if redo { "redo" } else { "undo" }}));
    }

    fn step_failed(&mut self, error: &Error) {
        self.editor
            .feedback_error("errors.annotation.history", error);
    }

    #[cfg(test)]
    pub(super) fn annotations_panel_open(&self) -> bool {
        self.panel_open(super::tab::Panel::Annotations)
    }

    pub(super) fn keep_every_tool(&self, cx: &gpui::App) -> bool {
        self.is_whiteboard(cx) || cx.global::<Settings>().active.pen_tablet_mode
    }

    pub(super) fn keep_tool_active(&self, tool: Tool, cx: &gpui::App) -> bool {
        self.keep_every_tool(cx)
            || (cx.global::<Settings>().active.annotation_keep_active && tool != Tool::Note)
    }

    pub(super) fn can_toggle_keep_tool_active(&self, cx: &gpui::App) -> bool {
        !self.keep_every_tool(cx) && self.tool_in_hand(cx) != Some(Tool::Note)
    }

    pub(super) fn set_keep_tool_active(&mut self, enabled: bool, cx: &mut Context<Self>) -> bool {
        if !self.can_toggle_keep_tool_active(cx) {
            return false;
        }
        Settings::set_preference(PreferenceEdit::AnnotationKeepActive(enabled), cx);
        self.record(json!({
            "event": "annotation-keep-active",
            "enabled": enabled,
        }));
        cx.notify();
        true
    }

    /// The tool a press of `source` on a page uses. The press, the cursor and the marked button all
    /// ask here. In Pen tablet mode the mouse leaves the tool to a pen that has touched a page, until
    /// a tool is chosen again without the pen.
    pub(super) fn tool_for(&self, source: evb_pointer::Source, cx: &gpui::App) -> Option<Tool> {
        self.editor.tool.filter(|_| {
            source != evb_pointer::Source::Mouse
                || !cx.global::<Settings>().active.pen_tablet_mode
                || pen_touches(cx) <= self.editor.mouse_chose_at
        })
    }

    pub(super) fn tool_in_hand(&self, cx: &gpui::App) -> Option<Tool> {
        self.tool_for(self.editor.in_hand, cx)
    }

    /// The mouse or a pen moved or pressed. A palm or finger changes nothing.
    pub(super) fn take_in_hand(&mut self, source: evb_pointer::Source, cx: &mut Context<Self>) {
        if source != evb_pointer::Source::Touch
            && source != self.editor.in_hand
            && !self.editor.foreign_annotation_event(source, None)
        {
            self.editor.in_hand = source;
            if self.tool_in_hand(cx).is_some() {
                self.retire_form_notice();
            }
            cx.notify();
        }
    }

    /// A pen touched a page: from now on it has the tools.
    pub(super) fn pen_touched(&mut self, cx: &mut Context<Self>) {
        let PenTouches(count) = pen_touches(cx);
        cx.set_global(PenTouches(count + 1));
        cx.notify();
    }

    /// The tool or the dragged area is done: the pointer that was on before comes back, the Hand or
    /// Text selection. With something selected the reader goes on with that, so Text selection
    /// stays, and a picture being placed keeps it until `clear_picture`. Whatever takes the presses on the page next calls this first: only one does at a time.
    pub(super) fn end_tool(&mut self) {
        self.retire_form_notice();
        self.drag = None;
        self.area = None;
        if self.editor.busy() {
            return;
        }
        let hand_before = self.editor.hand_before;
        let placing = self.editor.image.is_some();
        if self.editor.tool.is_some() {
            self.hand = hand_before && self.editor.selected.is_empty() && !placing;
        }
        self.editor.disarm();
        self.editor.hand_before = hand_before && placing;
    }

    /// The reader chose the Hand or Text selection.
    pub(super) fn choose_pointer(&mut self, hand: bool, cx: &mut Context<Self>) {
        self.cancel_capture(cx);
        self.end_tool();
        self.editor.hand_before = false;
        self.hand = hand;
        if hand && let Some(doc) = &mut self.document {
            doc.text.clear();
        }
        cx.notify();
    }

    /// Gives the next area dragged on a page to `action`, or calls that off.
    pub(super) fn toggle_area(&mut self, action: Action, cx: &mut Context<Self>) {
        let on = self.area != Some(action);
        if on && self.editor.tool.is_some() && self.editor.busy() {
            return;
        }
        self.end_tool();
        self.area = on.then_some(action);
        cx.notify();
    }

    /// Arms `tool` for the next press on a page, or ends it when its button is marked as on.
    pub(super) fn arm(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if self.editor.busy() || !self.can_annotate() {
            return;
        }
        self.cancel_capture(cx);
        self.retire_form_notice();
        self.drag = None;
        self.area = None;
        // A shortcut can arrive while the last pointer to move was the pen.
        let source = evb_pointer::current().source;
        self.take_in_hand(source, cx);
        if self.tool_for(source, cx) == Some(tool) {
            self.end_tool();
        } else {
            let hand_before = match self.editor.tool {
                Some(_) => self.editor.hand_before,
                None => self.hand || self.editor.hand_before,
            };
            self.editor.disarm();
            self.hand = false;
            self.editor.tool = Some(tool);
            self.editor.hand_before = hand_before;
            self.editor.select(None);
            if source == evb_pointer::Source::Mouse {
                self.editor.mouse_chose_at = pen_touches(cx);
            }
        }
        self.record(json!({"event":"tool","tool":format!("{:?}", self.editor.tool)}));
        cx.notify();
    }

    pub(super) fn edit_draft(
        &mut self,
        note: NoteDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.raise_card(note.id()) {
            self.editor.select(Some(note.id().to_owned()));
            window.focus(&self.editor.draft_focus(cx).unwrap(), cx);
            cx.notify();
            return;
        }
        if !note.sticky_note() && self.editor.label_draft().is_some() {
            self.after_note(window, cx, move |v, w, cx| v.edit_draft(note, w, cx));
            return;
        }
        let view = cx.entity_id();
        let note = match self.shared() {
            Some(shared) => {
                match shared.update(cx, |doc, cx| doc.edit_note(&self.tab.id, view, note, cx)) {
                    Ok(note) => note,
                    Err((tab, id)) => {
                        cx.defer(move |cx| {
                            use crate::workspace::session;
                            if let Some((handle, viewer)) = session::find_tab(&tab, cx) {
                                let _ = handle.update(cx, |workspace, window, cx| {
                                    session::activate_if_inactive(window);
                                    workspace.activate_tab(&tab, window, cx);
                                    viewer.update(cx, |v, cx| {
                                        if v.editor.raise_card(&id) {
                                            window.focus(&v.editor.draft_focus(cx).unwrap(), cx);
                                            cx.notify();
                                        }
                                    });
                                });
                            }
                        });
                        return;
                    }
                }
            }
            None => note,
        };
        let note_id = note.id().to_owned();
        let page = note.page();
        let exists = self
            .edit_snapshot()
            .is_some_and(|(_, edits)| edits.get(&note_id).is_some());
        let mut draft = Draft::new(note, None, cx);
        draft.in_history = exists;
        if draft.note.sticky_note()
            && let Some(&(anchor, size)) = self.editor.note_placements.get(&note_id)
        {
            draft.window.anchor = Some(anchor);
            draft.window.size = size;
        }
        window.focus(&draft.field.focus_handle(cx), cx);
        self.editor.foreground(draft);
        self.sync_note(cx);
        self.sync_note_lock(cx);
        self.editor.select(Some(note_id.clone()));
        self.suppress_note_tooltip(&note_id, window, cx);
        self.hide_edited_label();
        self.editor.carry = None;
        self.editor.feedback_key("");
        self.record(json!({"event":"note-edit","page":page}));
        cx.notify();
    }

    /// A press with the draw tool starts a stroke on the page under it.
    pub(super) fn stroke_from(&mut self, position: Point<Pixels>) -> bool {
        // A stroke made while a Save runs joins the edits that Save does not hold.
        if self.editor.tool != Some(Tool::Draw) || self.editor.busy_non_save() {
            return false;
        }
        // Nothing could keep a stroke while a page is added or moved, so none is drawn.
        let Some(doc) = self.document.as_ref().filter(|_| self.can_annotate()) else {
            return true;
        };
        if let Some((number, pdf)) = doc.text.pdf_point(position) {
            let page = doc.pages[number - 1];
            self.editor.stroke = Some(Stroke::new(
                number as u32 - 1,
                crate::pilot_edit::geometry::marker_point(page, pdf),
            ));
        }
        true
    }

    /// The pointer extends the stroke on its own page, a point at a time once it moved far enough.
    pub(super) fn stroke_to(&mut self, position: Point<Pixels>) -> bool {
        let Some(doc) = &self.document else {
            return false;
        };
        let Some(stroke) = self.editor.stroke.as_mut() else {
            return false;
        };
        let page = doc.pages[stroke.page_index as usize];
        let page_pixels =
            doc.text
                .placement(stroke.page_index as usize + 1)
                .map_or([0.; 2], |place| {
                    let mut size = [
                        f64::from(f32::from(place.bounds.size.width)),
                        f64::from(f32::from(place.bounds.size.height)),
                    ];
                    // Marker axes already include intrinsic page rotation. Only the
                    // additional view turn swaps them relative to the screen bounds.
                    if !self.rotation.is_multiple_of(180) {
                        size.swap(0, 1);
                    }
                    size
                });
        let sample = evb_pointer::current();
        for [x, y] in sample.positions([position.x.into(), position.y.into()]) {
            stroke.extend(
                doc.text
                    .pdf_point_on(stroke.page_index as usize + 1, gpui::point(px(x), px(y)))
                    .map(|pdf| crate::pilot_edit::geometry::marker_point(page, pdf)),
                page_pixels,
            );
        }
        true
    }

    /// The pointer lifts: the stroke joins the history as one ink annotation.
    pub(super) fn stroke_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(stroke) = self.editor.stroke.take() else {
            return self.editor.tool == Some(Tool::Draw);
        };
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return true;
        };
        edits.set_author(Settings::author_name(cx));
        let (color, opacity) = self.tool_style(Action::Draw, cx);
        let width = cx
            .global::<Settings>()
            .active
            .annotation_styles
            .ink_thickness;
        let page_index = stroke.page_index;
        let paths = stroke.finish();
        match edits.ink(page_index, &paths, color, width, opacity) {
            Ok(id) => {
                if !self.commit_edits(edits, cx) {
                    return true;
                }
                if self.keep_tool_active(Tool::Draw, cx) {
                    self.editor.select(None);
                } else {
                    self.editor.tool = None;
                    self.editor.hand_before = false;
                    self.editor.select(Some(id));
                }
                self.record(json!({"event":"ink-added","page":page_index + 1,
                    "points":paths.iter().map(Vec::len).sum::<usize>(),"paths":paths.len()}));
            }
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.create", &error),
        }
        cx.notify();
        true
    }

    pub(super) fn note_pointer(
        &mut self,
        position: Point<Pixels>,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.busy() {
            return true;
        }
        if let Some(doc) = &self.document
            && let Some(at) = doc.marker_at(position)
            && let Some(card) = self.editor.cards.iter().rev().find(|card| {
                card.note.annotation().page_index == at.0
                    && doc.hits_pin(card.note.annotation(), position)
            })
        {
            let id = card.note.id().to_owned();
            let focus = card.field.focus_handle(cx);
            let movable = crate::pilot_edit::kinds::movable(card.note.annotation());
            self.suppress_note_tooltip(&id, window, cx);
            self.editor.raise_card(&id);
            self.editor.select(Some(id.clone()));
            window.focus(&focus, cx);
            if movable && self.can_annotate() {
                self.start_move(id, at, position, false, true);
            }
            cx.notify();
            return true;
        }
        if let Some(sticky) = self.editor.active().map(|draft| draft.note.sticky_note()) {
            let hit_note = self
                .document
                .as_ref()
                .and_then(|doc| doc.note_entity_at(position))
                .map(|entity| entity.identity.id.clone());
            if let Some(hit_id) = hit_note {
                self.suppress_note_tooltip(&hit_id, window, cx);
                self.after_note(window, cx, move |viewer, window, cx| {
                    viewer.editor.select(Some(hit_id));
                    if !shift {
                        viewer.edit_selected(window, cx);
                    }
                    cx.notify();
                });
                return true;
            }
            if !sticky {
                window.focus(&self.focus, cx);
                self.leave_label(window, cx);
                return true;
            }
        }
        let tool = match self.editor.tool {
            Some(tool @ (Tool::Note | Tool::Text)) if !self.editor.busy() => tool,
            _ => return false,
        };
        // What the tool made before is taken up again, not covered by a new one.
        if self.document.as_ref().is_some_and(|doc| match tool {
            Tool::Note => doc.note_entity_at(position).is_some(),
            _ => doc
                .entity_at_with_selection(position, &[])
                .is_some_and(|entity| entity.kind == crate::history::annotations::Kind::TextBox),
        }) {
            return false;
        }
        let text_size = cx.global::<Settings>().active.annotation_styles.text_size;
        let Some(doc) = &mut self.document else {
            return false;
        };
        let Some((number, point)) = doc.text.pdf_point(position) else {
            return true;
        };
        let page = doc.pages[number - 1];
        doc.text.clear();
        if tool == Tool::Text {
            self.editor.placing = Some(Label::new(
                number,
                page,
                point,
                position,
                text_size,
                self.rotation,
            ));
            window.focus(&self.focus, cx);
            cx.notify();
            return true;
        }
        let placed = NoteDraft::sticky(
            number as u32 - 1,
            page,
            point,
            self.tool_style(tool.action(), cx).0,
        );
        self.open_draft(placed, window, cx)
    }

    pub(super) fn open_draft(
        &mut self,
        placed: Result<NoteDraft, Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(tool) = self.editor.tool
            && !self.keep_tool_active(tool, cx)
        {
            if tool == Tool::Note {
                self.end_tool();
            } else {
                // The new text box is selected, to be moved and resized.
                self.editor.tool = None;
            }
        }
        let note = match placed {
            Ok(note) => note.authored(Settings::author_name(cx)),
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.create", &error);
                cx.notify();
                return true;
            }
        };
        self.edit_draft(note, window, cx);
        true
    }

    pub(crate) fn unsaved_notes(&self, cx: &gpui::App) -> Vec<NoteDraft> {
        self.editor
            .snapshots(cx)
            .filter(NoteDraft::has_local_changes)
            .collect()
    }

    pub fn has_unsaved_note(&self, cx: &gpui::App) -> bool {
        self.editor.snapshots(cx).any(|n| n.has_local_changes())
    }

    pub(super) fn sync_note(&mut self, cx: &mut Context<Self>) {
        if let Some(list) = self.tab.sidebar.as_mut().and_then(|s| s.notes.as_mut()) {
            list.drafts_changed = true;
        }
        if let Some(shared) = self.shared() {
            let view = cx.entity_id();
            let notes = self
                .editor
                .restore_order()
                .map(|d| (d.snapshot(cx), d.field.read(cx).is_composing()))
                .collect();
            shared.update(cx, |shared, cx| {
                shared.sync_cards(&self.tab.id, view, notes, cx)
            });
        }
    }

    /// A page operation starts only without unsaved notes. Until this view knows where the pages
    /// went, an open card takes no text, so none can be left without its page.
    pub(super) fn note_waits_for_pages(&self, cx: &gpui::App) -> bool {
        self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            shared.paging()
                || (shared.generation != self.shown_generation()
                    && !matches!(shared.moves_since(self.shown_generation()), Ok(None)))
        })
    }

    pub(super) fn sync_note_lock(&mut self, cx: &mut Context<Self>) {
        let waits = self.note_waits_for_pages(cx);
        for draft in &self.editor.cards {
            let locked = waits || crate::pilot_edit::locked(draft.note.annotation());
            draft
                .field
                .update(cx, |field, cx| field.set_read_only(locked, cx));
        }
    }

    /// Ends the commit of a draft that is gone, with the close or Optimize that waited on it. Its
    /// worker still runs, but ends nothing itself: by then another command may be under way.
    pub(super) fn end_dropped_commit(&mut self, cx: &mut Context<Self>) {
        if self.editor.label_draft().is_none() && self.editor.busy == Some(BusyKind::Other) {
            self.editor.busy = None;
            self.sync_loading_delays(cx);
            self.settle_close(false, cx);
            self.resume_ocr_save(cx);
        }
    }

    /// A new editor, for another document or after a confirmed discard.
    pub(super) fn reset_editor(&mut self, cx: &mut Context<Self>) {
        self.editor.cards.clear();
        self.end_dropped_commit(cx);
        self.editor = Editor::default();
    }

    /// Single owner for synchronizing an open note or FreeText label draft
    /// whenever this view takes a new document history (`shared_changed`,
    /// `reopen`, or same-pane `history`):
    /// - If the card is unchanged relative to its own base, it follows the
    ///   current entity (updating base, field text, page, and place while
    ///   keeping cursor and card size when text is unchanged), or closes
    ///   silently if the entity is gone.
    /// - If the card has local typed or style changes, those changes are never
    ///   discarded and stay unsaved.
    /// - `session_undo_key` is cleared whenever the ledger head moved away from
    ///   it so a new edit never coalesces into an undone step.
    pub(super) fn follow_note_draft(
        &mut self,
        moved: Option<
            &Result<Option<crate::history::pages::PageMap>, crate::workspace::document::Forgotten>,
        >,
        cx: &mut Context<Self>,
    ) {
        if !self.editor.composing() {
            return;
        }
        self.sync_note_lock(cx);
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(edits) = doc.edits.as_ref() else {
            return;
        };
        let label = self.editor.label_draft().is_some();
        let mut follow = |draft: &mut Draft| {
            if edits.ready()
                && draft.note.is_recovered()
                && let Some(&page) = doc.pages.get(draft.note.annotation().page_index as usize)
            {
                let selected = self
                    .editor
                    .selected
                    .iter_mut()
                    .find(|id| id.as_str() == draft.note.id());
                edits.reconcile_recovered_note(&mut draft.note, page);
                if let Some(id) = selected {
                    draft.note.id().clone_into(id);
                }
            }
            if edits.last_command_key() != draft.session_undo_key {
                draft.session_undo_key = None;
            }
            let snapshot = draft.snapshot(cx);
            let entity = edits.get(snapshot.id()).filter(|entity| match moved {
                Some(Err(_)) => false,
                Some(Ok(map)) => entity.follows(snapshot.annotation(), map.as_ref()),
                None => entity.follows(snapshot.annotation(), None),
            });
            if snapshot.has_local_changes() || (snapshot.touched() && entity.is_some()) {
                if let Some(Ok(Some(map))) = moved
                    && let Some(page) = map.map(snapshot.annotation().page_index)
                {
                    draft.note.set_page_index(page);
                }
                return true;
            }
            if let Some(entity) = entity {
                let bounds = crate::pilot_edit::kinds::bounds;
                if entity.page_index != snapshot.annotation().page_index
                    || bounds(entity) != bounds(snapshot.annotation())
                {
                    draft.note.grow_from(None);
                }
                draft.in_history = true;
                draft.note.follow_entity(entity);
                let next = NoteDraft::editing(entity)
                    .map(|d| d.text)
                    .unwrap_or_default();
                if next != snapshot.text {
                    draft
                        .field
                        .update(cx, |f, cx| f.sync_text(&next, false, None, cx));
                }
                return true;
            }
            if draft.in_history {
                return !edits.ready();
            }
            match moved {
                Some(Ok(Some(map))) => {
                    if let Some(page) = map.map(snapshot.annotation().page_index) {
                        draft.note.set_page_index(page);
                        true
                    } else {
                        false
                    }
                }
                Some(Err(_)) => false,
                _ => true,
            }
        };
        self.editor.cards.retain_mut(&mut follow);
        if self.editor.active.is_some() && self.editor.active().is_none() {
            self.editor.active = None;
            self.editor.select(None);
            self.editor.carry = None;
            self.editor.feedback_key("");
        }
        if label && self.editor.label_draft().is_none() {
            self.end_dropped_commit(cx);
            self.document.as_mut().unwrap().refresh_slices(None);
        }
        self.hide_edited_label();
        self.sync_note(cx);
    }

    /// Escape closes the text box or the note window and keeps what was written there. A text box
    /// left without text closes as it was before.
    pub(super) fn escape_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .editor
            .active()
            .is_some_and(|d| !d.note.sticky_note() && d.field.read(cx).text().trim().is_empty())
        {
            self.cancel_note(window, cx);
        } else {
            self.finish_note(FinishNote::Leave, window, cx)
        }
    }

    /// A command belongs to this submission, never to the next draft or
    /// another tab. Only a successful commit can release it to the caller.
    pub(super) fn after_note(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.finish_note(FinishNote::Then(Box::new(run)), window, cx);
    }

    pub(super) fn save_and_close(
        &mut self,
        scope: crate::workspace::close::Scope,
        changes: crate::workspace::close::Changes,
        saving: super::controls::Saving,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::controls::Saving;
        self.controls.closing = Some((scope, changes));
        if self.shared().is_some_and(|s| s.read(cx).ocr_save.is_some()) {
            return self.publish_with_receipt(SaveIntent::Save, None, cx);
        }
        if matches!(saving, Saving::SaveAs | Saving::NewCopy(_)) {
            self.disarm_save_retry(cx);
        }
        self.keep_note_open_then(window, cx, move |viewer, window, cx| {
            if viewer
                .shared()
                .is_some_and(|shared| shared.read(cx).dirty())
            {
                viewer.save_guarded(saving, window, cx);
            } else {
                viewer.settle_close(true, cx);
            }
        });
    }

    /// Applies a picture being placed and flushes any open note or label into the
    /// document history without closing its window, then runs `run` (Save, Save As, or Repair and Save).
    pub(super) fn keep_note_open_then(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.editor.editing() {
            self.finish_note(FinishNote::KeepOpenThen(Box::new(run)), window, cx);
        } else {
            run(self, window, cx);
        }
    }

    /// Another view of this document, or its window, takes over. What is written here joins the
    /// shared history now, so a Save there writes it too. The card stays open.
    pub(crate) fn share_open_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shared = self
            .shared()
            .is_some_and(|shared| shared.read(cx).views() > 1);
        if shared
            && !self.editor.busy()
            && self.controls.deciding_close().is_none()
            && (self.editor.image.is_some() || self.has_unsaved_note(cx))
            && !self.note_waits_for_pages(cx)
        {
            self.finish_note(FinishNote::Share, window, cx);
        }
    }

    /// The close whose question is open here, or whose answer is being carried out.
    pub(crate) fn deciding_close(&self) -> Option<crate::workspace::close::Scope> {
        self.controls.deciding_close()
    }

    pub(super) fn cancel_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy() {
            return;
        }
        if let Some(draft) = self.editor.take_active() {
            let closed_id = draft.note.id().to_owned();
            let keep_selected = (!draft.note.sticky_note() || draft.note.markup_comment())
                && self
                    .document
                    .as_ref()
                    .and_then(|doc| doc.edits.as_ref())
                    .is_some_and(|edits| edits.get(&closed_id).is_some());
            if !keep_selected && self.editor.selected() == Some(closed_id.as_str()) {
                self.editor.select(None);
            }
            self.editor.carry = None;
            if !draft.note.sticky_note()
                && let Some(doc) = &mut self.document
            {
                doc.refresh_slices(None);
            }
            self.sync_note(cx);
            self.editor.feedback_key("");
            if draft.note.sticky_note() || draft.field.focus_handle(cx).is_focused(window) {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn composing_card(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        let cards = &self.editor.cards;
        let draft = cards.iter().find(|d| d.field.read(cx).is_composing())?;
        Some(draft.field.focus_handle(cx))
    }

    pub(crate) fn target_focused_note(&mut self, window: &Window, cx: &gpui::App) -> bool {
        let focused = |d: &&Draft| d.field.focus_handle(cx).is_focused(window);
        let Some(d) = self.editor.cards.iter().find(focused) else {
            return false;
        };
        self.editor.active = Some(d.id());
        self.editor.select(Some(d.note.id().to_owned()));
        true
    }
    pub(super) fn commit_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_note(FinishNote::Commit, window, cx);
    }

    /// Submit the cards together. No field advances its baseline until the whole
    /// history change is admitted. An inline label still needs its appearance worker.
    pub(super) fn flush_cards(
        &mut self,
        sharing: bool,
        moving: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut batch = None;
        let mut ids = Vec::new();
        let mut keys = Vec::new();
        for draft in &self.editor.cards {
            if moving.is_some_and(|id| id != draft.note.id()) {
                continue;
            }
            draft.field.update(cx, |f, _| f.end_undo_step());
            let page = draft.note.page();
            let composing = draft.field.read(cx).is_composing();
            if composing || page > self.pages().len() {
                let focus = draft.field.focus_handle(cx);
                self.editor.active = Some(draft.id());
                if page <= self.pages().len() {
                    self.jump(page)
                }
                window.focus(&focus, cx);
                self.editor.feedback_key(if composing {
                    "errors.annotation.finishNote"
                } else {
                    "errors.annotation.notePageUnavailable"
                });
                cx.notify();
                return false;
            }
            if !draft.note.sticky_note() {
                continue;
            }
            let mut note = draft.snapshot(cx);
            if (!note.has_local_changes() && (moving.is_none() || draft.in_history))
                || (sharing && crate::workspace::session::discards_note(&self.tab.id, &note, cx))
            {
                continue;
            }
            if batch.is_none() {
                batch = self.edit_snapshot().map(|(_, edits)| edits)
            }
            let Some(edits) = batch.as_mut() else {
                return false;
            };
            let page = self.pages()[page - 1];
            if edits.ready() {
                edits.reconcile_recovered_note(&mut note, page);
            }
            ids.push(note.id().to_owned());
            match edits.accept_sticky_session(note, draft.session_undo_key) {
                Ok(key) => keys.push(key),
                Err(error) => {
                    self.editor
                        .feedback_error("errors.annotation.draftKept", &error);
                    return false;
                }
            }
        }
        let Some(edits) = batch else { return true };
        if !self.commit_with_notes(edits.clone(), &ids, cx) {
            return false;
        }
        for draft in &mut self.editor.cards {
            if let Some(i) = ids.iter().position(|id| id == draft.note.id())
                && let Some(entity) = edits.get(&ids[i])
            {
                draft.session_undo_key = keys[i];
                draft.note.follow_entity(entity);
                draft.in_history = true;
            }
        }
        self.sync_note(cx);
        true
    }

    fn finish_note(&mut self, intent: FinishNote, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.busy() {
            if matches!(intent, FinishNote::Then(_) | FinishNote::KeepOpenThen(_)) {
                self.settle_close(false, cx);
            }
            return;
        }
        if !self.finish_image(true, cx) {
            self.settle_close(false, cx);
            return;
        }
        let sharing = matches!(intent, FinishNote::Share);
        if matches!(
            intent,
            FinishNote::Then(_) | FinishNote::KeepOpenThen(_) | FinishNote::Share
        ) {
            if !self.flush_cards(sharing, None, window, cx) {
                self.settle_close(false, cx);
                cx.notify();
                return;
            }
            if let Some(label) = self.editor.label() {
                if matches!(intent, FinishNote::Then(_)) {
                    self.editor.active = Some(label.id());
                }
            } else {
                if let FinishNote::Then(run) | FinishNote::KeepOpenThen(run) = intent {
                    run(self, window, cx);
                }
                return;
            }
        }
        // Saving a background label must not change the keyboard or inspector target.
        let keep_open = matches!(intent, FinishNote::KeepOpenThen(_) | FinishNote::Share);
        let draft = if keep_open {
            self.editor.label()
        } else {
            self.editor.active()
        };
        if matches!(intent, FinishNote::Leave | FinishNote::Share)
            && draft.is_some_and(|d| {
                crate::workspace::session::discards_note(&self.tab.id, &d.snapshot(cx), cx)
            })
        {
            return;
        }
        if draft.is_none_or(|d| !d.snapshot(cx).has_local_changes()) {
            match intent {
                FinishNote::Then(run) => {
                    self.cancel_note(window, cx);
                    return run(self, window, cx);
                }
                FinishNote::KeepOpenThen(run) => return run(self, window, cx),
                FinishNote::Leave => return self.cancel_note(window, cx),
                FinishNote::Share => return,
                FinishNote::Commit | FinishNote::DeleteComment => {}
            }
        }
        let Some(draft) = draft else {
            return;
        };
        let Some((doc, edits)) = self
            .document
            .as_ref()
            .and_then(|doc| Some((doc, doc.edits.as_ref()?)))
        else {
            self.settle_close(false, cx);
            return;
        };
        let existing_sticky = draft.note.sticky_note() && edits.get(draft.note.id()).is_some();
        if matches!(intent, FinishNote::Commit)
            && existing_sticky
            && !draft.snapshot(cx).has_local_changes()
        {
            return self.cancel_note(window, cx);
        }
        let command_target = matches!(intent, FinishNote::Then(_) | FinishNote::KeepOpenThen(_))
            .then(|| (self.shown_generation(), edits.generation()));
        let mut note = draft.note.clone();
        let session_undo_key = draft.session_undo_key;
        let (id, number) = (doc.id, note.page());
        let Some(&page) = number.checked_sub(1).and_then(|index| doc.pages.get(index)) else {
            self.editor
                .feedback_key("errors.annotation.notePageUnavailable");
            self.settle_close(false, cx);
            cx.notify();
            return;
        };
        if edits.ready() {
            edits.reconcile_recovered_note(&mut note, page);
        }
        let mut committed_style = note.style_snapshot();
        // A box in the history keeps its width and place. The writer adds the lines it needs.
        let written = edits.get(note.id()).is_some();
        if (note.grows().is_some() || !written)
            && let Some(rect) = draft.label_rect(doc, window, cx)
        {
            if written {
                note.restyle_label("rect", json!(rect));
                committed_style.insert("rect".into(), json!(rect));
            } else {
                note.set_box_rect(rect);
            }
        }
        let field = draft.field.clone();
        self.editor.carry = None;
        let submitted = if keep_open {
            field.read(cx).entry().map(str::to_owned)
        } else if matches!(intent, FinishNote::DeleteComment) && note.markup_comment() {
            Some(String::new())
        } else if existing_sticky {
            field.update(cx, Field::begin_commit_allow_empty)
        } else {
            field.update(cx, Field::begin_commit)
        };
        let Some(text) = submitted else {
            if !keep_open {
                self.editor.feedback_key("noteWindow.writeNote");
                self.record(json!({"event":"note-incomplete"}));
                window.focus(&field.focus_handle(cx), cx);
                self.settle_close(false, cx);
                cx.notify();
            }
            return;
        };
        note.text = text;
        let note_id = note.id().to_owned();
        let field_id = field.entity_id();
        let sticky = note.sticky_note().then(|| digest(&note.text));
        let finish = move |viewer: &mut Self,
                           result: Result<(PilotEdit, Option<u64>), Error>,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
            match result {
                Ok((edits, next_key)) => {
                    let committed_entity =
                        keep_open.then(|| edits.get(&note_id).cloned()).flatten();
                    if !viewer.commit_with_notes(edits, std::slice::from_ref(&note_id), cx) {
                        if !keep_open {
                            field.update(cx, |field, cx| field.finish_commit(false, cx));
                            if !sharing && !crate::application::update::sealed(cx) {
                                window.focus(&field.focus_handle(cx), cx);
                            }
                        }
                        viewer.settle_close(false, cx);
                        cx.notify();
                        return;
                    }
                    if !keep_open {
                        field.update(cx, |field, cx| field.finish_commit(true, cx));
                    }
                    if keep_open {
                        if let Some(draft) =
                            viewer.editor.cards.iter_mut().find(|d| d.id() == field_id)
                        {
                            draft.session_undo_key = next_key;
                            if let Some(entity) = committed_entity.as_ref() {
                                draft.in_history = true;
                                draft.note.sync_committed(entity, &committed_style);
                            }
                        }
                        viewer.hide_edited_label();
                        viewer.sync_note(cx);
                        viewer.editor.feedback_key("");
                    } else {
                        viewer.editor.active = Some(field_id);
                        viewer.cancel_note(window, cx);
                        if let Some(digest) = sticky {
                            viewer.record(json!({"event":"note-added","page":number,"kind":"note","draft":digest}));
                        } else {
                            viewer.record(json!({"event":"note-added","page":number}));
                        }
                    }
                    if let FinishNote::Then(run) | FinishNote::KeepOpenThen(run) = intent {
                        run(viewer, window, cx)
                    }
                }
                Err(error) => {
                    if !keep_open {
                        field.update(cx, |field, cx| field.finish_commit(false, cx));
                    }
                    viewer
                        .editor
                        .feedback_error("errors.annotation.draftKept", &error);
                    if keep_open {
                        viewer.editor.refused_label = Some(field_id);
                    } else {
                        window.focus(&field.focus_handle(cx), cx);
                    }
                    let kept = field.read(cx).text().to_owned();
                    viewer.record(
                        json!({"event":"note-refused","code":error.code,"draft":digest(&kept)}),
                    );
                    viewer.settle_close(false, cx);
                }
            }
            cx.notify();
        };
        // A sticky note or markup comment needs no new FreeText appearance.
        if note.sticky_note() {
            let mut edits = edits.clone();
            let result = edits
                .accept_sticky_session(note, session_undo_key)
                .map(|next_key| (edits, next_key));
            finish(self, result, window, cx);
            return;
        }
        let shape = edits.prepare_note(note, page);
        self.editor.busy = Some(BusyKind::Other);
        self.editor.feedback_key("noteWindow.saving");
        self.sync_loading_delays(cx);
        let worker = cx.background_executor().spawn(async move { shape() });
        cx.spawn_in(window, async move |this, cx| {
            let result = worker.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                // This draft went while the engine shaped it: `end_dropped_commit` ended its command.
                if !viewer.editor.cards.iter().any(|d| d.id() == field_id) {
                    return;
                }
                viewer.editor.busy = None;
                viewer.sync_loading_delays(cx);
                let result = result.and_then(|note| {
                    // A plain commit joins the latest history. A command also
                    // names the bytes and edits shown when it was requested.
                    let (_, mut edits) = viewer
                        .edit_snapshot()
                        .filter(|(doc, edits)| {
                            doc.id == id
                                && command_target.is_none_or(|(generation, history)| {
                                    edits.generation() == history
                                        && viewer.shared().is_none_or(|doc| {
                                            let shared = doc.read(cx);
                                            shared.current(generation).is_ok()
                                                && shared.edits.as_ref().is_some_and(|edits| {
                                                    edits.generation() == history
                                                })
                                        })
                                })
                        })
                        .ok_or_else(|| {
                            Error::new(
                                "stale",
                                cx.global::<Settings>()
                                    .active
                                    .strings
                                    .text("errors.pageOps.changed"),
                            )
                        })?;
                    let next_key = edits.accept_note_session(note, session_undo_key)?;
                    Ok((edits, next_key))
                });
                finish(viewer, result, window, cx);
                viewer.resume_ocr_save(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Ends a close that waited on a Save: on with it once the edits are published, else abandoned with
    /// the edits kept.
    pub(super) fn settle_close(&mut self, published: bool, cx: &mut Context<Self>) {
        // An Optimize waiting on this Save runs now, or says why not (M18).
        self.optimize_saved(published, cx);
        if let Some((scope, changes)) = self.controls.closing.take() {
            cx.emit(if published {
                super::TabEvent::Discarded {
                    scope,
                    changes: Box::new(changes),
                }
            } else {
                super::TabEvent::Cancelled(scope)
            });
        }
    }

    /// As `publish` leaves the view while its Save runs. `closing`: the reader chose Save in the question of
    /// that close.
    #[cfg(test)]
    pub(crate) fn wait_for_save_for_test(
        &mut self,
        closing: Option<crate::workspace::close::Scope>,
    ) {
        self.editor.busy = Some(BusyKind::Saving);
        self.controls.closing = closing.map(|scope| (scope, Default::default()));
    }

    /// The reader types: the open note's field has the text, and the document hears of it.
    #[cfg(test)]
    pub(crate) fn type_note_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        // Restoring a fresh draft would add a sibling and leave focus on the old field.
        let card = self.editor.active().expect("an open note");
        card.field
            .update(cx, |field, cx| field.restore_draft_text(text, cx));
        self.sync_note(cx);
    }

    #[cfg(test)]
    pub(crate) fn editor_notice_for_test(&self) -> String {
        self.editor.notice_json().to_string()
    }

    #[cfg(test)]
    pub(crate) fn has_editor_feedback_for_test(&self) -> bool {
        !self.editor.notice_json().is_null()
    }

    #[cfg(test)]
    pub(crate) fn set_editor_feedback_for_test(&mut self, message: impl Into<String>) {
        self.editor
            .feedback_key_with_detail("errors.annotation.updateNote", message.into());
    }

    /// Whether `save` can open the file picker, as far as that is known before the store is asked.
    pub(super) fn save_picks_a_file(&self, cx: &gpui::App) -> bool {
        self.retained_output()
            || self
                .shared()
                .is_some_and(|shared| shared.read(cx).save_needs_name())
    }

    /// The `save` command: the edits into the current destination through the store. A document with no
    /// destination a plain Save may write (a protected signed original or an opened picture) goes to Save As.
    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        self.save_with_receipt(None, cx);
    }

    /// The `receipt` goes along where the reader has to choose a file first.
    pub(super) fn save_with_receipt(
        &mut self,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        let repair = self.shared().is_some_and(|shared| {
            shared
                .read(cx)
                .failed_save
                .is_some_and(|failure| failure.kind == SaveKind::Repair)
        });
        if self.shared().is_some_and(|s| s.read(cx).ocr_save.is_some()) {
            self.publish_with_receipt(SaveIntent::Save, receipt, cx);
        } else if self.save_picks_a_file(cx) {
            // It has no place of its own that a Save could write to.
            self.save_as_with_receipt(receipt, cx);
        } else if repair {
            self.publish_with_receipt(SaveIntent::Repair, receipt, cx);
        } else {
            // Also after a Save As that failed: only one that succeeded gives the document another file.
            self.publish_with_receipt(SaveIntent::Save, receipt, cx);
        }
    }

    pub(crate) fn disk_notice(&mut self, key: &'static str, cx: &mut Context<Self>) {
        self.editor.feedback_key(key);
        cx.notify();
    }

    #[cfg(test)]
    fn save_refused(&mut self, error: Error, cx: &mut Context<Self>) {
        self.save_refused_intent(error, SaveKind::Save, cx);
    }

    fn save_refused_intent(&mut self, error: Error, intent: SaveKind, cx: &mut Context<Self>) {
        let mut failed = None;
        // A copy that was chosen and could not begin still needs a decision, also when the document is busy.
        let is_kept = match error.code.as_str() {
            "unprotected" | "unchanged" | "restarting" => false,
            "busy" => matches!(intent, SaveKind::SaveAs | SaveKind::NewCopy),
            _ => true,
        };
        if is_kept && let Some(shared) = self.shared().cloned() {
            let owner = self.document.as_ref().map(|doc| (cx.entity_id(), doc.id));
            shared.update(cx, |shared, cx| {
                shared.refuse_save(intent, owner, cx);
                failed = shared.failed_save;
            });
        }
        self.show_save_failure(&error, failed, cx);
    }

    /// `failed`: the attempt that the notice tells of, which its Retry repeats.
    fn show_save_failure(
        &mut self,
        error: &Error,
        failed: Option<SaveFailure>,
        cx: &mut Context<Self>,
    ) {
        self.settle_close(false, cx);
        self.record(json!({"event":"save-refused","code":error.code}));
        let notice = Self::save_notice(error, self.has_open_edits(cx));
        self.editor.feedback_refused(notice, error);
        self.editor.failed = failed;
    }

    fn save_notice(error: &Error, unsaved: bool) -> NoticeText {
        let key = match error.code.as_str() {
            "restarting" => "updates.restartingStatus",
            "online-only" => "errors.file.onlineOnly",
            "file-read-only" => "errors.save.fileReadOnly",
            "permission-denied" => "errors.save.permissionDenied",
            "file-busy" => "errors.save.fileBusy",
            "drive-silent" => "errors.save.driveSilent",
            "choice-timed-out" => "errors.save.choiceTimedOut",
            "conflict" => "errors.save.originalChanged",
            "original-missing" => "errors.save.originalUnreadable",
            "working-copy-missing" => "errors.save.workingCopyMissing",
            "too-large" => "errors.save.tooLargeForEdit",
            "validation" | "corrupt-xref" | "invalid-request" => "errors.save.validation",
            "disk-full" => "errors.save.diskFull",
            "revision" => "errors.save.documentChanged",
            "io" => "errors.save.writeFailed",
            "publication" => "errors.save.publicationNotWritten",
            "native-failure" | "protocol" | "exited" | "save" | "free-text" | "shape" | "image"
            | "markup" => "errors.save.nativeFailure",
            "signed-original" => "errors.save.signedOriginal",
            "incomplete-original" => "errors.save.incompleteOriginal",
            "name-taken" => "errors.save.nameTaken",
            "reserved-target" => "errors.save.reservedTarget",
            "save-as" => "errors.save.chooseName",
            "unchanged" => "errors.save.noPendingEdits",
            "unprotected" => "errors.save.unencryptedDescription",
            "busy" => "notifications.documentBusyTitle",
            _ => "errors.save.otherFailure",
        };
        NoticeText::from_error(error, key).for_save(unsaved)
    }

    /// The initiating tab can have been replaced while the document was saving.
    fn detached_save_error(
        error: &Error,
        document: &crate::workspace::document::SharedDocument,
        cx: &mut gpui::App,
    ) {
        let path = document.destination();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let notice = Self::save_notice(error, document.unsaved())
            .render(&cx.global::<Settings>().active.strings);
        let notice = format!("\u{2068}{name}\u{2069} · {notice}");
        crate::app_log::error(&format!("save refused: {error}"));
        cx.defer(move |cx| crate::workspace::session::add_lasting_notice(notice, cx));
    }

    /// The bytes a Save wrote could not be read again.
    pub(super) fn reopen_failed(&mut self, detail: String, cx: &gpui::App) {
        let notice = NoticeText::Key("errors.save.reopenFailed").for_save(self.has_open_edits(cx));
        self.editor.feedback_notice(notice, Some(detail), false);
    }

    /// The document on view and the failed attempt that its notice tells of.
    pub(super) fn told_failure(&self) -> (Option<u64>, Option<SaveFailure>) {
        (self.document.as_ref().map(|doc| doc.id), self.editor.failed)
    }

    /// What this view's notice tells of, once more. A new name is asked for again. A folder too, but only while no
    /// view has saved or been refused since. Only a Save writes the document's own file, and only while no view
    /// has asked for a name since either.
    pub(super) fn save_again(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let target = self.document.as_ref().map(|doc| doc.id);
        let failed = self.editor.failed;
        let is_last = (self.shared()).is_some_and(|it| it.read(cx).failed_save == failed);
        let (command, origin) = match failed.map(|failed| failed.kind) {
            Some(SaveKind::NewCopy) => return self.ask_new_copy(window, cx),
            Some(SaveKind::SaveAs) => (Command::SaveAs, Origin::Toolbar),
            // As the status bar, which repeats this very attempt and compares it again before it writes.
            Some(SaveKind::Save | SaveKind::Repair) if is_last => {
                (Command::Save, Origin::StatusBar)
            }
            _ => {
                self.editor.feedback_key("");
                return cx.notify();
            }
        };
        self.dispatch(Action::Reader(command), origin, target, window, cx);
    }

    /// The `Save a copy` of a notice, in place of the attempt it tells of. Like a Save As it takes an open note
    /// along and asks what a Save As asks, and its chooser ends the authority of earlier retries. When a view has
    /// saved or been refused since, also while it waits for the note or an answer, it asks for no folder.
    pub(super) fn ask_new_copy(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let saving = super::controls::Saving::NewCopy(self.editor.failed);
        if !saving.current(self, cx) {
            self.editor.feedback_key("");
            return cx.notify();
        }
        self.keep_note_open_then(window, cx, |viewer, window, cx| {
            viewer.save_guarded(saving, window, cx);
        });
    }

    /// The `save-as` command: a destination from the picker, which proposes the current name, a copy's
    /// name for a protected PDF, or another one beside a damaged original that must stay.
    pub(super) fn save_as_with_receipt(
        &mut self,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        self.pick_save_as(None, receipt, cx);
    }

    pub(super) fn disarm_save_retry(&self, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared() {
            shared.update(cx, |shared, cx| shared.disarm_retry(cx));
        }
    }

    /// The chooser of this document failed when its tab showed another one already.
    fn detached_choice_error(
        shared: &Entity<crate::workspace::document::SharedDocument>,
        kind: SaveKind,
        chooser: u64,
        error: &Error,
        receipt: Option<SaveReceipt>,
        cx: &mut gpui::AsyncApp,
    ) {
        shared.update(cx, |document, cx| {
            if document.is_newest_chooser(chooser) {
                document.refuse_save(kind, None, cx);
            }
            Self::detached_save_error(error, document, cx);
        });
        if let Some(receipt) = receipt {
            receipt.finish(Err(error.to_string()));
        }
    }

    /// Whether a view of this document has chosen another place for a copy since this one did.
    fn is_older_copy(&self, cx: &Context<Self>) -> bool {
        let chosen = self.editor.copy_choice.zip(self.shared());
        chosen.is_some_and(|(serial, shared)| !shared.read(cx).is_newest_copy(serial))
    }

    /// Its drive or a question took so long that a newer choice came first. What that one says stays.
    fn drop_older_copy(&mut self, receipt: Option<SaveReceipt>, cx: &mut Context<Self>) {
        if let Some(receipt) = receipt {
            receipt.finish(Err("Another copy was chosen since.".into()));
        }
        self.record(json!({"event":"save-refused","code":"older-copy"}));
        self.settle_close(false, cx);
        self.editor.feedback_key("errors.save.documentChanged");
        cx.notify();
    }

    fn choice_failed(
        &mut self,
        chooser: u64,
        kind: SaveKind,
        error: Error,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        if let Some(receipt) = receipt {
            receipt.finish(Err(error.to_string()));
        }
        let is_newest = self
            .shared()
            .is_some_and(|shared| shared.read(cx).is_newest_chooser(chooser));
        if is_newest {
            self.save_refused_intent(error, kind, cx);
        } else {
            self.show_save_failure(&error, None, cx);
        }
    }

    fn save_as_choice_failed(
        &mut self,
        chooser: u64,
        error: Error,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        self.choice_failed(chooser, SaveKind::SaveAs, error, receipt, cx);
    }

    /// `changed`: a file that was no longer the approved one. If the reader picks it again, its content is the
    /// approved version: on some volumes the time of the last change moves by itself, and would ask for ever.
    fn pick_save_as(
        &mut self,
        changed: Option<std::path::PathBuf>,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        if crate::application::update::sealed(cx) {
            if let Some(receipt) = receipt {
                receipt.finish(Err(
                    "EVB Viewer is restarting to install an update. Nothing was saved.".into(),
                ));
            }
            self.settle_close(false, cx);
            return;
        }
        if self.editor.busy() {
            self.settle_close(false, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            self.settle_close(false, cx);
            return;
        };
        let source = shared.read(cx).destination();
        let directory = crate::output::folder(&source);
        let plan = shared.read(cx).save_as_name_plan();
        if let Some((Some(own), fallback)) = plan {
            let (tx, destination) = futures::channel::oneshot::channel();
            let turn = receipt.as_ref().map(|r| r.turn.clone());
            self.pick_save_as_from(destination, changed, receipt, cx);
            let chooser = shared.read(cx).current_chooser();
            self.probe_before_prompt(
                shared,
                own,
                fallback,
                turn,
                chooser,
                tx,
                move |name, cx| cx.prompt_for_new_path(&directory, Some(&name)),
                cx,
            );
            return;
        }
        let name = plan.map(|(_, name)| name);
        let destination = cx.prompt_for_new_path(&directory, name.as_deref());
        self.pick_save_as_from(destination, changed, receipt, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_before_prompt<T: Send + 'static>(
        &self,
        shared: Entity<crate::workspace::document::SharedDocument>,
        own: std::path::PathBuf,
        fallback: String,
        turn: Option<crate::assistant::scope::Turn>,
        chooser: u64,
        tx: futures::channel::oneshot::Sender<gpui::Result<Option<T>>>,
        open: impl FnOnce(
            String,
            &mut App,
        ) -> futures::channel::oneshot::Receiver<gpui::Result<Option<T>>>
        + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let name = resolve_copy_name(own, fallback, cx.background_executor()).await;
            let current = this
                .read_with(cx, |v, cx| {
                    v.shared() == Some(&shared)
                        && turn.as_ref().is_none_or(|t| v.agent_current(t, cx))
                        && shared.read(cx).is_newest_chooser(chooser)
                })
                .unwrap_or(false);
            if !current {
                let _ = tx.send(Ok(None));
                return;
            }
            let rx = cx.update(|cx| open(name, cx));
            if let Ok(choice) = rx.await {
                let _ = tx.send(choice);
            }
        })
        .detach();
    }

    fn pick_save_as_from(
        &mut self,
        destination: futures::channel::oneshot::Receiver<gpui::Result<Option<std::path::PathBuf>>>,
        changed: Option<std::path::PathBuf>,
        mut receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            self.settle_close(false, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            self.settle_close(false, cx);
            return;
        };
        let mut chooser = shared.update(cx, |doc, cx| doc.open_chooser(&self.tab.id, cx));
        self.editor.busy = Some(BusyKind::Picker);
        // Asked again after a refusal, which stays on view.
        if changed.is_none() {
            self.editor.feedback_key("");
        }
        self.sync_loading_delays(cx);
        cx.spawn(async move |this, cx| {
            let choice = destination
                .await
                .map_err(|e| Error::new("dialog", e))
                .and_then(|value| value.map_err(|e| Error::new("dialog", e)));
            let closed = std::time::SystemTime::now();
            let choice = match &receipt {
                Some(r) if this.read_with(cx, |v, cx| r.stale(v, cx)).unwrap_or(true) => Ok(None),
                _ => choice,
            };
            let picked = choice.as_ref().ok().cloned().flatten();
            let serial = picked.is_some().then(|| {
                shared.update(cx, |document, cx| {
                    let serial = document.admit_copy(cx);
                    chooser = document.current_chooser();
                    serial
                })
            });
            let own = shared.read_with(cx, |document, _| document.destination());
            let choice = match choice {
                Ok(Some(path)) => {
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.editor.busy = Some(BusyKind::Saving);
                        viewer.sync_loading_delays(cx);
                    });
                    #[cfg(test)]
                    if let Some(gate) = take_choice_gate() {
                        let _ = gate.await;
                    }
                    files::run(path.clone(), cx.background_executor(), move || {
                        #[cfg(test)]
                        crate::store::drill::point("chooser-closed").unwrap();
                        look_at_choice(path, changed, own, closed)
                    })
                    .await
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            if !this
                .read_with(cx, |viewer, _| viewer.shared() == Some(&shared))
                .unwrap_or(false)
            {
                if let Err(error) = choice {
                    let receipt = receipt.take();
                    Self::detached_choice_error(
                        &shared,
                        SaveKind::SaveAs,
                        chooser,
                        &error,
                        receipt,
                        cx,
                    );
                }
                return;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.editor.busy = None;
                if receipt.as_ref().is_some_and(|r| r.stale(viewer, cx)) {
                    viewer.sync_loading_delays(cx);
                    return viewer.settle_close(false, cx);
                }
                if serial.is_some() {
                    viewer.editor.copy_choice = serial;
                }
                let is_newest = shared.read(cx).is_newest_chooser(chooser);
                match choice {
                    Err(_) if serial.is_some() && viewer.is_older_copy(cx) => {
                        viewer.drop_older_copy(receipt.take(), cx)
                    }
                    Ok(Some(intent)) => viewer.publish_with_receipt(intent, receipt.take(), cx),
                    Err(error) if !is_newest => {
                        viewer.save_as_choice_failed(chooser, error, receipt.take(), cx);
                    }
                    Err(error) if error.code == "conflict" => {
                        viewer.save_refused_intent(error, SaveKind::SaveAs, cx);
                        viewer.pick_save_as(picked, receipt.take(), cx);
                    }
                    Ok(None) => {
                        if let Some(receipt) = receipt.take() {
                            receipt.finish(Err("Save As cancelled.".into()));
                        }
                        viewer.settle_close(false, cx);
                        viewer.editor.feedback_key("");
                        viewer.record(json!({"event":"save-cancelled"}));
                    }
                    Err(error) => viewer.save_as_choice_failed(chooser, error, receipt.take(), cx),
                }
                viewer.resume_ocr_save(cx);
                // Only now, so that the sign of the Save stays where one began.
                viewer.sync_loading_delays(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Save As into a folder that the reader picks, under a name that no other Save can still change.
    pub(super) fn save_new_copy(&mut self, receipt: Option<SaveReceipt>, cx: &mut Context<Self>) {
        if crate::application::update::sealed(cx) {
            if let Some(receipt) = receipt {
                receipt.finish(Err(
                    "EVB Viewer is restarting to install an update. Nothing was saved.".into(),
                ));
            }
            return self.settle_close(false, cx);
        }
        if self.editor.busy() {
            return self.settle_close(false, cx);
        }
        let Some(shared) = self.shared().cloned() else {
            return self.settle_close(false, cx);
        };
        let prompt = gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        };
        let (own, fallback) = Self::new_copy_name_plan(shared.read(cx));
        if let Some(own) = own {
            let (tx, folder) = futures::channel::oneshot::channel();
            let (name_tx, name_rx) = futures::channel::oneshot::channel();
            let turn = receipt.as_ref().map(|r| r.turn.clone());
            self.save_new_copy_from_channel(folder, Some(name_rx), fallback.clone(), receipt, cx);
            let chooser = shared.read(cx).current_chooser();
            self.probe_before_prompt(
                shared,
                own,
                fallback,
                turn,
                chooser,
                tx,
                move |name, cx| {
                    let _ = name_tx.send(name);
                    cx.prompt_for_paths(prompt)
                },
                cx,
            );
            return;
        }
        let folder = cx.prompt_for_paths(prompt);
        self.save_new_copy_from_channel(folder, None, fallback, receipt, cx);
    }

    fn new_copy_name_plan(
        shared: &crate::workspace::document::SharedDocument,
    ) -> (Option<std::path::PathBuf>, String) {
        if let Some(plan) = shared.save_as_name_plan() {
            return plan;
        }
        let name = shared
            .destination()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        (None, name)
    }

    #[cfg(test)]
    fn save_new_copy_from(
        &mut self,
        folder: futures::channel::oneshot::Receiver<gpui::Result<Option<Vec<std::path::PathBuf>>>>,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        let Some(shared) = self.shared().cloned() else {
            return self.settle_close(false, cx);
        };
        let (_, name) = Self::new_copy_name_plan(shared.read(cx));
        self.save_new_copy_from_channel(folder, None, name, receipt, cx);
    }

    fn save_new_copy_from_channel(
        &mut self,
        folder: futures::channel::oneshot::Receiver<gpui::Result<Option<Vec<std::path::PathBuf>>>>,
        name_rx: Option<futures::channel::oneshot::Receiver<String>>,
        fallback: String,
        mut receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            return self.settle_close(false, cx);
        }
        let Some(shared) = self.shared().cloned() else {
            return self.settle_close(false, cx);
        };
        let chooser = shared.update(cx, |document, cx| document.open_chooser(&self.tab.id, cx));
        self.editor.busy = Some(BusyKind::Picker);
        self.sync_loading_delays(cx);
        cx.spawn(async move |this, cx| {
            let folder = match folder.await {
                Ok(Ok(chosen)) => Ok(chosen.and_then(|mut folders| folders.pop())),
                Ok(Err(error)) => Err(Error::new("dialog", error)),
                Err(error) => Err(Error::new("dialog", error)),
            };
            if !this
                .read_with(cx, |viewer, _| viewer.shared() == Some(&shared))
                .unwrap_or(false)
            {
                if let Err(error) = folder {
                    let receipt = receipt.take();
                    Self::detached_choice_error(
                        &shared,
                        SaveKind::NewCopy,
                        chooser,
                        &error,
                        receipt,
                        cx,
                    );
                }
                return;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.editor.busy = None;
                viewer.sync_loading_delays(cx);
                if receipt.as_ref().is_some_and(|r| r.stale(viewer, cx)) {
                    viewer.settle_close(false, cx);
                } else {
                    let name = name_rx
                        .and_then(|mut rx| rx.try_recv().ok().flatten())
                        .unwrap_or(fallback);
                    viewer.new_copy_folder_chosen(chooser, folder, name, receipt.take(), cx);
                }
                viewer.resume_ocr_save(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn new_copy_folder_chosen(
        &mut self,
        chooser: u64,
        folder: Result<Option<std::path::PathBuf>, Error>,
        name: String,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        match folder {
            Ok(Some(folder)) => {
                self.editor.copy_choice = self
                    .shared()
                    .cloned()
                    .map(|shared| shared.update(cx, |document, cx| document.admit_copy(cx)));
                self.publish_with_receipt(SaveIntent::NewCopy(folder.join(name)), receipt, cx)
            }
            // The refusal stays, with its way out.
            Ok(None) => {
                if let Some(receipt) = receipt {
                    receipt.finish(Err("Save As cancelled.".into()));
                }
                self.settle_close(false, cx);
            }
            // Still a copy: Retry asks for its folder again and never writes the document's own file.
            Err(error) => self.choice_failed(chooser, SaveKind::NewCopy, error, receipt, cx),
        }
    }

    /// Recognition preserves page geometry. Like a note, Save need only wait for moved pages.
    pub(super) fn resume_ocr_save(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let doc = shared.read(cx);
        let Some((owner, _)) = &doc.ocr_save else {
            return;
        };
        if owner != &self.tab.id
            || doc.ocr.active()
            || doc.changing_bytes()
            || doc.importing_annotations()
            || doc.has_open_picture()
            || self.editor.busy()
            || self.note_waits_for_pages(cx)
        {
            return;
        }
        let (_, intent) = shared.update(cx, |doc, _| doc.ocr_save.take().unwrap());
        self.editor.copy_choice = None;
        if self.has_unsaved_note(cx) {
            let view = cx.entity();
            cx.defer(move |cx| {
                cx.with_window(view.entity_id(), |window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.keep_note_open_then(window, cx, move |viewer, _, cx| {
                            viewer.publish_with_receipt(intent, None, cx);
                        });
                    });
                });
            });
        } else {
            self.publish_with_receipt(intent, None, cx);
        }
    }

    /// Saves on a worker through the shared document: the edits are frozen here, and the Save settles
    /// against the history as it is when it ends. Every view of the document then reopens the bytes that
    /// hold the edits, at the place it shows.
    pub(super) fn publish_with_receipt(
        &mut self,
        intent: SaveIntent,
        mut receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        if receipt.as_ref().is_some_and(|r| r.stale(self, cx)) || self.editor.busy() {
            self.settle_close(false, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            self.settle_close(false, cx);
            return;
        };
        let repair = matches!(intent, SaveIntent::Repair);
        let save_as = intent.chosen().is_some();
        if save_as && self.is_older_copy(cx) {
            return self.drop_older_copy(receipt.take(), cx);
        }
        if shared.read(cx).ocr.active() || shared.read(cx).ocr_save.is_some() {
            if let Some(receipt) = receipt {
                receipt.finish(Err(
                    "Wait for text recognition to finish before saving.".into()
                ));
                return;
            }
            shared.update(cx, |doc, cx| {
                if let Some((owner, _)) = &mut doc.ocr_save
                    && !save_as
                {
                    owner.clone_from(&self.tab.id);
                } else {
                    doc.ocr_save = Some((self.tab.id.clone(), intent));
                }
                if self.controls.closing.as_ref().is_some_and(|(_, changes)| {
                    doc.ocr_job().is_some_and(|job| changes.jobs.contains(&job))
                }) {
                    doc.cancel_ocr(cx);
                }
                cx.notify();
            });
            return;
        }
        if let Some((id, page)) = shared.read(cx).unfinished_note() {
            let strings = &cx.global::<Settings>().active.strings;
            let detail = format!("{} {page} · {id}", strings.text("annotations.page"));
            self.editor
                .feedback_key_with_detail("errors.annotation.finishNote", detail.clone());
            if let Some(receipt) = receipt {
                receipt.finish(Err(format!("Finish the note on {detail} before saving.")));
            }
            self.settle_close(false, cx);
            cx.notify();
            return;
        }
        if !repair && !save_as && !shared.read(cx).dirty() {
            if shared.read(cx).ocr.unseen {
                shared.update(cx, |doc, cx| {
                    doc.ocr.saved = true;
                    cx.notify();
                });
            }
            if shared.read(cx).save_failed() {
                shared.update(cx, |shared, cx| {
                    shared.clear_save_failure(cx);
                });
            }
            self.editor.feedback_key("");
            self.settle_close(true, cx);
            if let Some(receipt) = receipt.take()
                && !self.unsaved(cx)
            {
                receipt.finish(Ok(super::agent::nothing_to_save()));
            }
            cx.notify();
            return;
        }
        let (revision, pages): (&str, std::sync::Arc<[PageBox]>) = match &self.document {
            Some(doc) => (&doc.revision, doc.pages.as_slice().into()),
            // The generated working revision is complete. There are no page edits to
            // write and no external source to import before the store publishes it.
            None if save_as && !repair => ("", Default::default()),
            None => {
                self.settle_close(false, cx);
                return;
            }
        };
        #[cfg(test)]
        {
            self.editor.last_publish_target = Some(intent.chosen().map(std::path::Path::to_owned));
        }
        let ticket = shared.update(cx, |shared, cx| {
            shared.begin_save(intent.clone(), revision, pages, cx)
        });
        let ticket = match ticket {
            None if save_as => {
                let error = Error::new("busy", "Another Save of this document runs.");
                if let Some(receipt) = receipt.take() {
                    receipt.finish(Err(error.to_string()));
                }
                self.save_refused_intent(error, intent.kind(), cx);
                cx.notify();
                return;
            }
            None => {
                // Another view's Save runs: this close does not wait on it.
                self.settle_close(false, cx);
                self.editor.feedback_key("");
                cx.notify();
                return;
            }
            // The file picked for a copy is the protected original: the reader answers for that too.
            Some(Err(error)) if error.code == "unprotected" && save_as => {
                self.ask_unprotected(intent, receipt.take(), cx);
                cx.notify();
                return;
            }
            Some(Err(error)) => {
                if let Some(receipt) = receipt.take() {
                    receipt.finish(Err(error.to_string()));
                }
                self.save_refused_intent(error, intent.kind(), cx);
                cx.notify();
                return;
            }
            Some(Ok(ticket)) => ticket,
        };
        self.editor.busy = Some(BusyKind::Saving);
        self.editor.announce_saved = false;
        self.editor.feedback_key("");
        self.sync_loading_delays(cx);
        // Never behind other work on a drive that does not answer: Save As to another one is the way out.
        let work = files::run_apart(cx.background_executor(), move || ticket.run());
        let slow = shared.downgrade();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(crate::workspace::document::LONG_SAVE)
                .await;
            // Its views say so from now on (`notice_toasts`).
            let _ = slow.update(cx, |document, cx| {
                document.settle_flushes();
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let done = work.await;
            // Settle once on the document. Only a live view of this document may
            // continue a request by asking the reader for another destination.
            let (result, partial, later, own, attached, repick, changed, failed) =
                shared.update(cx, |document, cx| {
                    let result = document.finish_save(done, cx);
                    let attached = this
                        .upgrade()
                        .filter(|view| view.read(cx).shared() == Some(&shared));
                    let mut repick = false;
                    // Asked only of a real conflict, once this Save is settled for everybody else.
                    let mut changed = None;
                    if let Err(error) = &result {
                        if let Some(view) = &attached {
                            // What a newer choice has found keeps its owner and its Retry, and nothing opens a
                            // chooser when the reader has gone on.
                            if !document.was_overtaken() {
                                if let Some(failure) = &mut document.failed_save {
                                    failure.owner = view
                                        .read(cx)
                                        .document
                                        .as_ref()
                                        .map(|doc| (view.entity_id(), doc.id));
                                }
                                if error.code == "conflict"
                                    && let SaveIntent::SaveAs { path, fact } = &intent
                                {
                                    changed = Some((path.clone(), fact.clone()));
                                } else if error.code == "save-as" && !save_as {
                                    document.failed_save = None;
                                    repick = true;
                                }
                            }
                        } else {
                            Self::detached_save_error(error, document, cx);
                        }
                        if !repick
                            && changed.is_none()
                            && let Some(receipt) = receipt.take()
                        {
                            receipt.finish(Err(error.to_string()));
                        }
                    }
                    let failed = document.failed_save.filter(|_| !document.was_overtaken());
                    (
                        result,
                        document.saved_without_waiting(),
                        document.unsaved(),
                        document.destination(),
                        attached,
                        repick,
                        changed,
                        failed,
                    )
                });
            if result.is_ok()
                && let Some(receipt) = receipt.take()
            {
                let end = if partial {
                    super::agent::saved_in_part()
                } else if later {
                    super::agent::saved_with_later_changes()
                } else {
                    json!({})
                };
                let place = match &intent {
                    SaveIntent::SaveAs { path, .. } => path,
                    SaveIntent::Save | SaveIntent::Repair | SaveIntent::NewCopy(_) => &own,
                };
                let place = json!({"savedPath": place.to_string_lossy()});
                receipt.finish(Ok(super::agent::completed(place, end)));
            }
            let Some(view) = attached else { return };
            view.update(cx, |viewer, cx| {
                if viewer.shared() != Some(&shared) {
                    return;
                }
                viewer.editor.busy = None;
                viewer.sync_loading_delays(cx);
                let page = viewer.page;
                match result {
                    Ok(saved) => {
                        use crate::pilot_edit::Saved;
                        viewer.record(json!({
                            "event": "saved",
                            "saveAs": save_as,
                            "page": page,
                            "kept": matches!(&saved, Saved::KeptOriginal(_)),
                            "repair": repair,
                            "partial": partial,
                        }));
                        viewer.editor.announce_saved = matches!(intent, SaveIntent::Save)
                            && matches!(saved, Saved::Done)
                            && !partial
                            && !later;
                        let adopted = saved != Saved::Unadopted;
                        match saved {
                            Saved::Done if viewer.retained_output() => viewer.editor.reset_tools(),
                            Saved::Done => viewer.editor.feedback_key(""),
                            Saved::LostRights { unacknowledged } => viewer.editor.feedback_notice(
                                NoticeText::Key("errors.save.savedLostRights"),
                                unacknowledged.then(|| {
                                    cx.global::<Settings>()
                                        .active
                                        .strings
                                        .text("errors.save.savedUnacknowledged")
                                        .to_owned()
                                }),
                                true,
                            ),
                            Saved::KeptOriginal(kept) => viewer.editor.feedback_notice(
                                NoticeText::FileName(
                                    "errors.save.savedOtherKept",
                                    kept.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                                None,
                                true,
                            ),
                            Saved::Unacknowledged => viewer
                                .editor
                                .feedback_key("errors.save.savedUnacknowledged"),
                            Saved::Unadopted => {
                                viewer.editor.feedback_key("errors.save.savedUnadopted")
                            }
                        }
                        viewer.editor.recovered_left = partial;
                        if partial && viewer.controls.closing.is_some() {
                            // The tab goes with its own notice.
                            let file = shared.read(cx).destination();
                            let file = file.file_name().unwrap_or_default().to_string_lossy();
                            let strings = &cx.global::<Settings>().active.strings;
                            let left = strings.text("errors.save.savedWithoutRecovered");
                            let notice = format!("\u{2068}{file}\u{2069} · {left}");
                            cx.defer(|cx| {
                                crate::workspace::session::add_lasting_notice(notice, cx)
                            });
                        }
                        viewer.settle_close(adopted, cx);
                    }
                    Err(error) => {
                        if repick {
                            viewer.pick_save_as(None, receipt.take(), cx);
                            if error.user_reason.is_some() {
                                viewer
                                    .editor
                                    .feedback_error("errors.save.chooseName", &error);
                            }
                        } else {
                            viewer.show_save_failure(&error, failed, cx);
                        }
                        if let Some((path, fact)) = changed {
                            viewer.ask_name_if_taken(path, fact, error, receipt.take(), cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Viewer {
    /// After a Save As that met a conflict: when another file took the name since the reader chose it, asks for the
    /// name again, unless the reader has gone on meanwhile. The refusal stays on view either way.
    fn ask_name_if_taken(
        &mut self,
        path: std::path::PathBuf,
        fact: Option<String>,
        error: Error,
        receipt: Option<SaveReceipt>,
        cx: &mut Context<Self>,
    ) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let told = self.told_failure();
        let chooser = shared.read(cx).current_chooser();
        let asked = path.clone();
        let work = files::run_apart(cx.background_executor(), move || {
            is_name_taken_since(asked, fact)
        });
        cx.spawn(async move |this, cx| {
            let is_taken = work.await;
            let mut receipt = receipt;
            let _ = this.update(cx, |viewer, cx| {
                let is_last = viewer.shared() == Some(&shared)
                    && viewer.told_failure() == told
                    && shared.read(cx).failed_save == told.1
                    && shared.read(cx).is_newest_chooser(chooser);
                if is_taken && is_last && !viewer.editor.busy() {
                    viewer.pick_save_as(Some(path), receipt.take(), cx);
                }
            });
            if let Some(receipt) = receipt {
                receipt.finish(Err(error.to_string()));
            }
        })
        .detach();
    }
}

/// Resolves a free `(copy)` filename beside `own` off the window thread, falling back on a silent drive.
async fn resolve_copy_name(
    own: std::path::PathBuf,
    fallback: String,
    executor: &gpui::BackgroundExecutor,
) -> String {
    use futures::FutureExt as _;
    let quick = fallback.clone();
    let work = files::run(own.clone(), executor, move || {
        crate::workspace::document::SharedDocument::resolve_save_as_name(own, fallback)
    });
    futures::select_biased! {
        name = work.fuse() => name,
        () = executor.timer(crate::store::reach::BRIEF).fuse() => quick,
    }
}

/// The Save As to `path`, which the chooser gave when it `closed`, with the version there that it replaces. A drive
/// that delivers has as long as it needs. A check that does not finish in time refuses the choice, so the tab can close.
fn look_at_choice(
    mut path: std::path::PathBuf,
    changed: Option<std::path::PathBuf>,
    own: std::path::PathBuf,
    closed: std::time::SystemTime,
) -> Result<Option<SaveIntent>, Error> {
    use crate::store::reach;
    let ending = |path: &std::path::Path| {
        let ending = path.extension()?.to_str()?.trim_end().to_lowercase();
        matches!(ending.as_str(), "pdf" | "djvu" | "djv").then_some(ending)
    };
    let asked = path.clone();
    let look = move || {
        // A file that is there was chosen as it is, such as the picture this document was made from.
        let completed = ending(&path).is_none() && matches!(path.try_exists(), Ok(false));
        if completed {
            let own = ending(&own).unwrap_or_else(|| "pdf".into());
            path.as_mut_os_string().push(format!(".{own}"));
        }
        let version = if changed.as_ref() == Some(&path) {
            file_witness(&path, true)
        } else {
            // The document knows the bytes of its own file. Its drive may hang, so nothing asks it here.
            witness::choice(&path, own != path)
        };
        // Asks the drive once more, so not on the window thread.
        let fact = version.map_err(|error| classify_save_as_choice_error(&path, error))?;
        // The question of the system was not about this file, so the chooser asks again.
        if fact.is_some() && (completed || witness::came_since(&path, closed)) {
            let mut error = Error::new("conflict", crate::store::replace::changed());
            error.user_reason =
                (completed || own != path).then_some(crate::engine::UserReason::OutputNameTaken);
            return Err(error);
        }
        Ok(Some(SaveIntent::SaveAs { path, fact }))
    };
    reach::while_it_delivers(&asked, reach::patience_for(&asked), look).unwrap_or_else(|| {
        Err(Error::new(
            "choice-timed-out",
            "The check did not finish in time.",
        ))
    })
}

/// Whether another file took the name since the reader chose it. `false` where the drive does not tell in time:
/// the conflict stays and offers Save As.
fn is_name_taken_since(path: std::path::PathBuf, fact: Option<String>) -> bool {
    use crate::store::reach;
    #[cfg(test)]
    crate::store::drill::point("save-as-compared").unwrap();
    let asked = path.clone();
    let is_taken = reach::within(&asked, reach::BRIEF, move || {
        is_approved(&path, fact.as_deref()).is_ok_and(|same| !same)
    });
    is_taken.unwrap_or(false)
}

fn classify_save_as_choice_error(path: &std::path::Path, error: std::io::Error) -> Error {
    let code = match crate::pilot_edit::write_error_code(&error) {
        "publication" | "drive-silent"
            if crate::application::online::is_online_only_failure(path, &error) =>
        {
            "online-only"
        }
        "publication" => "io",
        code => code,
    };
    Error::new(code, error)
}
