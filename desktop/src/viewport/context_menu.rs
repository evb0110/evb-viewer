//! Anchored canvas and outline (bookmarks) context menus (C3, handoff 7).
//!
//! Built on `ui::Menu<Choice>` and `ui::menu_layer` (#2736) without any modal
//! command lists. Every menu captures its target (`PointHit`, `generation`,
//! annotation ID, link target, or bookmark path) when opened so scrolling
//! while the menu is open never redirects an action, and closes cleanly when
//! the document's page set changes.
use super::{
    Source, Viewer,
    controls::{Choice, CopyForm},
    editor::{SWATCHES as ANNOTATION_COLOR_SWATCHES, color_name},
};
use crate::{
    application::update,
    history::annotations::{Entity, Kind},
    pilot_edit::NoteDraft,
    selection::layer::{LinkTarget, Phrase},
    shell::{
        catalog::Strings,
        commands::{Action, Origin},
        settings::Settings,
    },
    ui,
};
use gpui::{ClipboardItem, Context, KeyDownEvent, Pixels, Point, Window, point, px};
use serde_json::{Value, json};
use std::sync::Arc;

/// Stable's bookmark color presets (`app/constants/pdfColors.ts::BOOKMARK_COLOR_PRESETS`).
pub(super) const BOOKMARK_COLOR_PRESETS: [&str; 6] = [
    "#1f2937", "#1d4ed8", "#b91c1c", "#047857", "#7c3aed", "#c2410c",
];

/// Whether `event` is a standard keyboard context-menu trigger (`Shift+F10` or
/// the hardware `Menu` / `ContextMenu` key).
pub(super) fn is_context_menu_key(event: &KeyDownEvent) -> bool {
    if event.is_held {
        return false;
    }
    let m = event.keystroke.modifiers;
    let key = event.keystroke.key.as_str();
    (key == "f10" && m.shift && !m.control && !m.alt && !m.platform && !m.function)
        || ((key == "menu" || key == "contextmenu") && !m.modified())
}

/// A captured canvas context-menu action, holding every target snapshot taken
/// when the menu opened so fast scrolling never redirects it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum CanvasChoice {
    OpenLink(LinkTarget),
    CopyLink(String),
    OpenAnnotationNote {
        id: String,
        generation: u64,
    },
    CopyAnnotationText {
        text: String,
        /// Words may be missing.
        partial: bool,
    },
    SetAnnotationColor {
        ids: Arc<[String]>,
        color: &'static str,
        generation: u64,
    },
    DeleteAnnotation {
        ids: Arc<[String]>,
        generation: u64,
    },
    CopySelection,
    CopySelectionParagraphs,
    SearchSelection(Phrase),
    CopySelectionWithPage,
    MarkupSelection(Action),
    AddNoteHere {
        page: usize,
        page_point: [f64; 2],
        generation: u64,
    },
    AddNoteToSelection {
        generation: u64,
    },
    InsertImageFromFile {
        page: usize,
        page_point: [f64; 2],
        generation: u64,
    },
    PasteImageFromClipboard {
        page: usize,
        page_point: [f64; 2],
        generation: u64,
    },
}

impl CanvasChoice {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::OpenLink(_) => "open-link",
            Self::CopyLink(_) => "copy-link",
            Self::OpenAnnotationNote { .. } => "open-popup-note",
            Self::CopyAnnotationText { .. } => "copy-annotation-text",
            Self::SetAnnotationColor { .. } => "set-annotation-color",
            Self::DeleteAnnotation { .. } => "delete-annotation",
            Self::CopySelection => "copy-selection",
            Self::CopySelectionParagraphs => "copy-selection-paragraphs",
            Self::SearchSelection(_) => "search-selection",
            Self::CopySelectionWithPage => "copy-selection-with-page",
            Self::MarkupSelection(action) => action.descriptor().0,
            Self::AddNoteHere { .. } => "add-note-here",
            Self::AddNoteToSelection { .. } => "add-note-to-selection",
            Self::InsertImageFromFile { .. } => "insert-image-from-file",
            Self::PasteImageFromClipboard { .. } => "paste-image-from-clipboard",
        }
    }
}

/// An outline (bookmark) context-menu action; its target is captured beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BookmarkChoice {
    Edit,
    MoveUp,
    MoveDown,
    Indent,
    Outdent,
    AddSiblingAbove,
    AddSiblingBelow,
    AddChild,
    ToggleBold,
    ToggleItalic,
    SetColor(Option<&'static str>),
    Remove,
}

impl BookmarkChoice {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Edit => "bookmark-edit",
            Self::MoveUp => "bookmark-move-up",
            Self::MoveDown => "bookmark-move-down",
            Self::Indent => "bookmark-indent",
            Self::Outdent => "bookmark-outdent",
            Self::AddSiblingAbove => "bookmark-add-sibling-above",
            Self::AddSiblingBelow => "bookmark-add-sibling-below",
            Self::AddChild => "bookmark-add-child",
            Self::ToggleBold => "bookmark-toggle-bold",
            Self::ToggleItalic => "bookmark-toggle-italic",
            Self::SetColor(_) => "bookmark-set-color",
            Self::Remove => "bookmark-remove",
        }
    }
}

fn annotation_kind_key(entity: &Entity) -> &'static str {
    let field = |key: &str| entity.fields.get(key).and_then(Value::as_str);
    match entity.kind {
        Kind::TextMarkup => match field("subtype") {
            Some("Highlight") => "annotations.highlightLabel",
            Some("Underline") => "annotations.underlineLabel",
            Some("Squiggly") => "annotations.squiggleLabel",
            Some("StrikeOut") => "annotations.strikeOutLabel",
            _ => "annotations.annotationLabel",
        },
        Kind::Note => "annotations.popUpNoteLabel",
        Kind::TextBox => "annotations.inlineNoteLabel",
        Kind::PlacedImage => "annotations.imageLabel",
        Kind::Shape => match field("tool") {
            Some("draw") => "annotations.freehandLineLabel",
            Some("line") => "annotations.lineLabel",
            Some("arrow") => "annotations.arrowLabel",
            Some("rectangle") => "annotations.rectangleLabel",
            Some("circle") => "annotations.circleLabel",
            Some("polygon") => "annotations.polygonLabel",
            _ => "annotations.annotationLabel",
        },
    }
}

fn annotation_delete_key(entity: &Entity) -> &'static str {
    let field = |key: &str| entity.fields.get(key).and_then(Value::as_str);
    match entity.kind {
        Kind::PlacedImage => "contextMenu.deleteImage",
        Kind::Note => "contextMenu.deleteStickyNote",
        Kind::TextMarkup => match field("subtype") {
            Some("Highlight") => "contextMenu.deleteHighlight",
            Some("Underline") => "contextMenu.deleteUnderline",
            Some("StrikeOut") => "contextMenu.deleteStrikethrough",
            Some("Squiggly") => "contextMenu.deleteSquiggly",
            _ => "contextMenu.deleteAnnotation",
        },
        Kind::TextBox | Kind::Shape => "contextMenu.deleteAnnotation",
    }
}

fn annotation_color(entity: &Entity) -> Option<String> {
    let raw = if entity.kind == Kind::Shape {
        entity
            .fields
            .get("strokeColor")
            .or_else(|| entity.fields.get("color"))
    } else {
        entity.fields.get("color")
    };
    match crate::history::semantic::color(raw) {
        Value::String(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn annotation_supports_color(entity: &Entity) -> bool {
    matches!(entity.kind, Kind::TextMarkup | Kind::Note | Kind::Shape)
}

/// The colour every one of `entities` has.
fn shared_color<'a>(entities: impl IntoIterator<Item = &'a Entity>) -> Option<String> {
    let mut colors = entities.into_iter().map(annotation_color);
    let first = colors.next()??;
    colors
        .all(|color| color.as_ref() == Some(&first))
        .then_some(first)
}

fn push_separator(entries: &mut Vec<ui::MenuEntry<Choice>>) {
    if !entries.is_empty() && !matches!(entries.last(), Some(ui::MenuEntry::Separator)) {
        entries.push(ui::MenuEntry::Separator);
    }
}

fn link_label(target: &LinkTarget, strings: &Strings) -> String {
    match target {
        LinkTarget::External(url) => strings
            .text("annotations.externalLink")
            .replace("{url}", &crate::selection::layer::link_address(url)),
        _ => strings.text("annotations.internalLink").to_owned(),
    }
}

impl Viewer {
    /// The note of an annotation, or the words that a mark without a note stands on. The flag says
    /// that words may be missing.
    pub(super) fn annotation_copy_text(&self, entity: &Entity) -> (String, bool) {
        let key = match entity.kind {
            Kind::TextBox => "text",
            _ => "contents",
        };
        let text = entity.fields.get(key).and_then(Value::as_str);
        let text = text.unwrap_or_default().trim();
        if !text.is_empty() {
            return (text.to_owned(), false);
        }
        let words = self.word_of(entity).unwrap_or_default();
        (words.text, !words.complete)
    }

    /// Right-click on the document canvas at `position` (C3, handoff 7).
    ///
    /// Samples `point_hit(position)` once, captures every target (`page`,
    /// `page_point`, `annotation`, `selected_text`, `link`, and `generation`),
    /// and opens the annotation menu. Page actions stay in the separate page menu.
    pub(super) fn canvas_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_input() || !update::accepting(cx) {
            return;
        }
        let Some(hit) = self.point_hit(position) else {
            // Empty canvas beside pages falls back to Stable's page menu.
            self.page_menu(None, position, window, cx);
            return;
        };
        let focus = self.focus_state(window, cx);
        let is_pdf = focus.pdf;
        let mut has_selection = hit.selected_text
            || self
                .document
                .as_ref()
                .is_some_and(|doc| doc.text.has_selection());
        // Non-PDF (e.g. DjVu) without link or selection falls back to the page menu.
        if !is_pdf && hit.link.is_none() && !has_selection {
            self.page_menu(Some(hit.page), position, window, cx);
            return;
        }

        let strings = cx.global::<Settings>().active.strings.clone();
        let generation = self.shown_generation();
        let editable = is_pdf && self.can_annotate() && !self.editor.busy();
        let mut entries: Vec<ui::MenuEntry<Choice>> = Vec::new();

        // 1. Link actions (handoff 7: activate_link(target, "context", cx)).
        if let Some(link) = hit.link {
            let label = link_label(&link, &strings);
            entries.push(
                ui::MenuItem::new(Choice::Canvas(CanvasChoice::OpenLink(link.clone())), label)
                    .into(),
            );
            if let LinkTarget::External(url) = link {
                entries.push(
                    ui::MenuItem::new(
                        Choice::Canvas(CanvasChoice::CopyLink(url.to_string())),
                        strings.text("contextMenu.copyTextToClipboard"),
                    )
                    .into(),
                );
            }
        }

        // 2. Annotation section (Stable `PdfAnnotationContextMenu.vue`).
        if let Some(annot_id) = hit.annotation
            && let Some(entity) = self
                .document
                .as_ref()
                .and_then(|doc| doc.edits.as_ref())
                .and_then(|edits| edits.get(&annot_id))
                .cloned()
        {
            // Match Stable: right-clicking an unselected annotation selects it
            // so the Annotations sidebar and Style Inspector reflect it at once.
            if !self.editor.selected.contains(&annot_id) {
                self.editor.select(Some(annot_id.clone()));
                // A press on the selected words is about them, whatever mark lies there.
                if !hit.selected_text {
                    if let Some(doc) = &mut self.document {
                        doc.text.clear();
                    }
                    has_selection = false;
                }
            }
            // On one of several selected annotations the menu is about all of them.
            let ids: Arc<[String]> = self.editor.selected.clone().into();
            let group: Vec<_> = ids.iter().filter_map(|id| self.annotation(id)).collect();
            let count = group.len();
            let several = count > 1;
            let current = shared_color(group.iter().copied());
            let colored = group.iter().all(|entity| annotation_supports_color(entity));
            let read_only = group
                .iter()
                .any(|entity| entity.fields.get("readOnly") == Some(&Value::Bool(true)));
            push_separator(&mut entries);
            let label = if several {
                strings.count("contextMenu.annotationsSelected", count)
            } else {
                strings.text(annotation_kind_key(&entity)).to_owned()
            };
            entries.push(ui::MenuEntry::LabelWithDot {
                label: label.to_uppercase().into(),
                color: current.clone().map(Into::into),
            });
            let is_image = entity.kind == Kind::PlacedImage;
            if !several && !is_image && NoteDraft::editing(&entity).is_some() {
                entries.push(
                    ui::MenuItem::new(
                        Choice::Canvas(CanvasChoice::OpenAnnotationNote {
                            id: annot_id.clone(),
                            generation,
                        }),
                        strings.text("contextMenu.openPopUpNote"),
                    )
                    .disabled(!editable)
                    .into(),
                );
            }
            if !several && !is_image {
                let (text, partial) = self.annotation_copy_text(&entity);
                let disabled = text.is_empty();
                entries.push(
                    ui::MenuItem::new(
                        Choice::Canvas(CanvasChoice::CopyAnnotationText { text, partial }),
                        strings.text("contextMenu.copyTextToClipboard"),
                    )
                    .disabled(disabled)
                    .into(),
                );
            }
            if colored {
                let swatches = ANNOTATION_COLOR_SWATCHES
                    .iter()
                    .map(|&hex| {
                        ui::MenuColorSwatch::new(
                            Choice::Canvas(CanvasChoice::SetAnnotationColor {
                                ids: ids.clone(),
                                color: hex,
                                generation,
                            }),
                            color_name(hex)
                                .map_or(hex, |key| strings.text(key))
                                .to_owned(),
                            Some(hex),
                        )
                        .selected(current.as_deref() == Some(hex))
                        .disabled(!editable || read_only)
                    })
                    .collect();
                entries.push(ui::MenuEntry::ColorSwatches {
                    label: strings.text("annotationProperties.color").to_owned().into(),
                    swatches,
                });
            }
            if read_only {
                let key = if group
                    .iter()
                    .any(|entity| crate::pilot_edit::locked(entity) && entity.kind == Kind::Note)
                {
                    "errors.annotation.lockedNote"
                } else {
                    "annotations.readOnlyBorderStyle"
                };
                entries.push(ui::MenuEntry::Label(strings.text(key).to_owned().into()));
            }
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::DeleteAnnotation { ids, generation }),
                    if several {
                        strings.count("contextMenu.deleteAnnotations", count)
                    } else {
                        strings.text(annotation_delete_key(&entity)).to_owned()
                    },
                )
                .danger()
                .disabled(!editable || read_only)
                .into(),
            );
        }

        // 3. Text selection & markup section (`PdfAnnotationContextMenu.vue`).
        if has_selection {
            push_separator(&mut entries);
            if is_pdf {
                entries.push(ui::MenuEntry::Label(
                    strings
                        .text("contextMenu.markupSelection")
                        .to_uppercase()
                        .into(),
                ));
            }
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::CopySelection),
                    strings.text("contextMenu.copyTextToClipboard"),
                )
                .shortcut(Action::Copy.hint())
                .into(),
            );
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::CopySelectionParagraphs),
                    strings.text("textReview.paragraphs"),
                )
                .shortcut(Action::CopyAsParagraphs.hint())
                .into(),
            );
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::CopySelectionWithPage),
                    strings.text("contextMenu.copyWithPageNumber"),
                )
                .into(),
            );
            if let Some(phrase) = self.selected_phrase() {
                entries.push(
                    ui::MenuItem::new(
                        Choice::Canvas(CanvasChoice::SearchSelection(phrase)),
                        strings.text("contextMenu.searchInDocument"),
                    )
                    .into(),
                );
            }
            if is_pdf {
                for (action, key) in [
                    (Action::Highlight, "contextMenu.highlight"),
                    (Action::Underline, "contextMenu.underline"),
                    (Action::StrikeOut, "contextMenu.strikethrough"),
                    (Action::Squiggly, "contextMenu.squiggly"),
                ] {
                    entries.push(
                        ui::MenuItem::new(
                            Choice::Canvas(CanvasChoice::MarkupSelection(action)),
                            strings.text(key),
                        )
                        .disabled(!editable)
                        .into(),
                    );
                }
            }
        }

        // 4. Add Note section (`PdfAnnotationContextMenu.vue`).
        if is_pdf {
            push_separator(&mut entries);
            entries.push(ui::MenuEntry::Label(
                strings.text("contextMenu.addNote").to_uppercase().into(),
            ));
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::AddNoteHere {
                        page: hit.page,
                        page_point: hit.page_point,
                        generation,
                    }),
                    strings.text("contextMenu.addNoteHere"),
                )
                .disabled(!editable)
                .into(),
            );
            if has_selection {
                entries.push(
                    ui::MenuItem::new(
                        Choice::Canvas(CanvasChoice::AddNoteToSelection { generation }),
                        strings.text("contextMenu.addNoteToSelection"),
                    )
                    .disabled(!editable)
                    .into(),
                );
            }

            // 5. Insert Image section (`PdfAnnotationContextMenu.vue`).
            push_separator(&mut entries);
            entries.push(ui::MenuEntry::Label(
                strings
                    .text("contextMenu.insertImage")
                    .to_uppercase()
                    .into(),
            ));
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::InsertImageFromFile {
                        page: hit.page,
                        page_point: hit.page_point,
                        generation,
                    }),
                    strings.text("contextMenu.insertImageFromFile"),
                )
                .disabled(!editable)
                .into(),
            );
            entries.push(
                ui::MenuItem::new(
                    Choice::Canvas(CanvasChoice::PasteImageFromClipboard {
                        page: hit.page,
                        page_point: hit.page_point,
                        generation,
                    }),
                    strings.text("contextMenu.pasteImageFromClipboard"),
                )
                .disabled(!editable)
                .into(),
            );
        }

        self.open_menu(
            strings.text("contextMenu.annotationMenu").to_owned(),
            entries,
            ui::MenuAnchor::Point(position),
            ui::menu::MenuLayout::PdfContext,
            window,
            cx,
        );
    }

    /// Keyboard context-menu trigger (`Shift+F10` or `Menu`) when `#pages` is
    /// focused: anchors at the current page's center (or viewport center).
    pub(super) fn canvas_context_menu_from_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self
            .document
            .as_ref()
            .and_then(|doc| doc.text.placement(self.page))
            .map(|placement| placement.bounds.center())
            .unwrap_or_else(|| {
                let size = window.viewport_size();
                point(size.width * 0.5, size.height * 0.5)
            });
        self.canvas_context_menu(position, window, cx);
    }

    /// A colour from the open annotation menu. The menu stays and marks the colour the
    /// annotations have now; it closes when the annotation is gone.
    fn recolor_from_menu(
        &mut self,
        ids: &[String],
        color: &str,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.targets_current(generation, cx)
            || ids.iter().any(|id| self.annotation(id).is_none())
        {
            self.close_menu(window, cx);
            return;
        }
        // Keep the menu's original targets, even if the selection has changed.
        if self
            .editor
            .selected_label()
            .or_else(|| self.editor.sticky_draft())
            .is_some_and(|n| ids == [n.id()])
        {
            self.pick_color(color, cx);
        } else {
            self.recolor_annotations(ids, color, cx);
        }
        let now = match self.editor.sticky_draft() {
            Some(draft) if ids.len() == 1 && draft.id() == ids[0] => {
                annotation_color(draft.annotation())
            }
            _ => shared_color(ids.iter().filter_map(|id| self.annotation(id))),
        };
        self.update_menu(
            |entries| {
                for entry in entries {
                    match entry {
                        ui::MenuEntry::LabelWithDot { color, .. } => {
                            *color = now.clone().map(Into::into);
                        }
                        ui::MenuEntry::ColorSwatches { swatches, .. } => {
                            for swatch in swatches {
                                swatch.selected = now.as_deref() == swatch.color;
                            }
                        }
                        _ => {}
                    }
                }
            },
            cx,
        );
    }

    fn annotation(&self, id: &str) -> Option<&Entity> {
        self.document.as_ref()?.edits.as_ref()?.get(id)
    }

    /// Executes a captured `CanvasChoice` against its snapshotted target.
    pub(super) fn run_canvas_choice(
        &mut self,
        choice: CanvasChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.label_draft().is_some()
            || self.editor.image.is_some()
            || self.has_unsaved_note(cx)
        {
            let open_id = self
                .editor
                .sticky_draft()
                .or_else(|| self.editor.label_draft())
                .map(|draft| draft.id().to_owned());
            match &choice {
                CanvasChoice::OpenLink(_)
                | CanvasChoice::CopyLink(_)
                | CanvasChoice::CopyAnnotationText { .. }
                | CanvasChoice::CopySelection
                | CanvasChoice::CopySelectionParagraphs
                | CanvasChoice::CopySelectionWithPage => {}
                CanvasChoice::OpenAnnotationNote { id, .. }
                    if open_id.as_deref() == Some(id.as_str()) =>
                {
                    if let Some(focus) = self.editor.draft_focus(cx) {
                        window.focus(&focus, cx);
                    }
                    cx.notify();
                    return;
                }
                CanvasChoice::SetAnnotationColor {
                    ids,
                    color,
                    generation,
                } if ids.len() == 1 && open_id.as_ref() == ids.first() => {
                    self.recolor_from_menu(ids, color, *generation, window, cx);
                    cx.notify();
                    return;
                }
                CanvasChoice::DeleteAnnotation { ids, generation }
                    if ids.len() == 1 && open_id.as_ref() == ids.first() =>
                {
                    if self.targets_current(*generation, cx) {
                        self.delete_open_note(window, cx);
                    }
                    cx.notify();
                    return;
                }
                _ => {
                    self.after_note(window, cx, move |viewer, window, cx| {
                        viewer.run_canvas_choice(choice, window, cx);
                    });
                    return;
                }
            }
        }
        match choice {
            CanvasChoice::OpenLink(target) => {
                self.activate_link(target, "context", cx);
            }
            CanvasChoice::CopyLink(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
            }
            CanvasChoice::OpenAnnotationNote { id, generation } => {
                if !self.targets_current(generation, cx) {
                    return;
                }
                self.editor.select(Some(id));
                self.edit_selected(window, cx);
            }
            CanvasChoice::CopyAnnotationText { text, partial } => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.controls.say_marked_words_copied(partial);
                    cx.notify();
                }
            }
            CanvasChoice::SetAnnotationColor {
                ids,
                color,
                generation,
            } => {
                self.recolor_from_menu(&ids, color, generation, window, cx);
            }
            CanvasChoice::DeleteAnnotation { ids, generation } => {
                if !self.targets_current(generation, cx) {
                    return;
                }
                self.delete_annotations(&ids, cx);
            }
            CanvasChoice::CopySelection => {
                let target = self.document.as_ref().map(|doc| doc.id);
                self.dispatch(Action::Copy, Origin::Menu, target, window, cx);
            }
            CanvasChoice::CopySelectionParagraphs => {
                let target = self.document.as_ref().map(|doc| doc.id);
                self.dispatch(Action::CopyAsParagraphs, Origin::Menu, target, window, cx);
            }
            CanvasChoice::CopySelectionWithPage => {
                self.copy_selection(CopyForm::WithPage, cx);
            }
            CanvasChoice::SearchSelection(phrase) => {
                self.search_phrase(phrase, window, cx);
            }
            CanvasChoice::MarkupSelection(action) => {
                self.mark_selection(action, cx);
            }
            CanvasChoice::AddNoteHere {
                page,
                page_point,
                generation,
            } => {
                if !self.targets_current(generation, cx)
                    || !self.can_annotate()
                    || self.editor.busy()
                {
                    return;
                }
                let Some(doc) = &mut self.document else {
                    return;
                };
                if !matches!(doc.source, Source::Pdf(_)) {
                    return;
                }
                let Some(&page_box) = doc.pages.get(page.saturating_sub(1)) else {
                    return;
                };
                doc.text.clear();
                let color = self
                    .tool_style(
                        Action::Reader(crate::shell::catalog::Command::QuickNote),
                        cx,
                    )
                    .0;
                let placed = NoteDraft::sticky(page as u32 - 1, page_box, page_point, color);
                self.open_draft(placed, window, cx);
            }
            CanvasChoice::AddNoteToSelection { generation } => {
                if !self.targets_current(generation, cx) {
                    return;
                }
                self.comment_selection(window, cx);
            }
            CanvasChoice::InsertImageFromFile {
                page,
                page_point,
                generation,
            } => {
                if !self.targets_current(generation, cx) {
                    return;
                }
                self.pick_image_at(Some((page, page_point)), cx);
            }
            CanvasChoice::PasteImageFromClipboard {
                page,
                page_point,
                generation,
            } => {
                if !self.targets_current(generation, cx) {
                    return;
                }
                self.paste_image_at(Some((page, page_point)), cx);
            }
        }
        cx.notify();
    }

    /// Outline (bookmarks) context menu: opens directly on right-click, `⋯`, or menu key.
    pub(super) fn bookmark_context_menu(
        &mut self,
        path: Vec<usize>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_input() || !update::accepting(cx) || path.is_empty() {
            return;
        }
        let Some(entries) = self.bookmark_menu_entries(&path, cx) else {
            return;
        };
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text("contextMenu.outlineMenu");
        let label = label.to_owned();
        self.record(json!({"event": "bookmark-context-menu"}));
        self.open_menu(
            label,
            entries,
            ui::MenuAnchor::Point(position),
            ui::tokens::CONTEXT_MENU_PREFERRED_WIDTH,
            window,
            cx,
        );
    }

    /// The rows of the menu of the bookmark at `path`.
    pub(super) fn bookmark_menu_entries(
        &mut self,
        path: &[usize],
        cx: &gpui::App,
    ) -> Option<Vec<ui::MenuEntry<Choice>>> {
        let state = self.bookmark_menu_state(path)?;
        let (bold, italic, color) = (state.bold, state.italic, state.color);
        let locked = !state.editable;
        let target = self.bookmark_identity(path)?;
        let item_choice = |choice| Choice::Bookmark(target.clone(), choice);
        let strings = cx.global::<Settings>().active.strings.clone();
        let toggles = vec![
            ui::MenuStyleToggle::new(
                item_choice(BookmarkChoice::ToggleBold),
                strings.text(if bold {
                    "bookmarks.disableBold"
                } else {
                    "bookmarks.enableBold"
                }),
                "ph:text-b",
                if bold {
                    ui::MenuStyleFlagState::On
                } else {
                    ui::MenuStyleFlagState::Off
                },
            )
            .disabled(locked),
            ui::MenuStyleToggle::new(
                item_choice(BookmarkChoice::ToggleItalic),
                strings.text(if italic {
                    "bookmarks.disableItalic"
                } else {
                    "bookmarks.enableItalic"
                }),
                "ph:text-italic",
                if italic {
                    ui::MenuStyleFlagState::On
                } else {
                    ui::MenuStyleFlagState::Off
                },
            )
            .disabled(locked),
        ];
        let swatches: Vec<ui::MenuColorSwatch<Choice>> = std::iter::once(
            ui::MenuColorSwatch::new(
                item_choice(BookmarkChoice::SetColor(None)),
                strings.text("bookmarks.defaultColor"),
                None,
            )
            .selected(color.is_none() && !state.color_mixed)
            .disabled(locked),
        )
        .chain(BOOKMARK_COLOR_PRESETS.iter().map(|&preset| {
            let name = color_name(preset).map_or(preset, |key| strings.text(key));
            let label = strings.text("bookmarks.setColor").replace("{color}", name);
            ui::MenuColorSwatch::new(
                item_choice(BookmarkChoice::SetColor(Some(preset))),
                label,
                Some(preset),
            )
            .selected(
                !state.color_mixed
                    && color
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(preset)),
            )
            .disabled(locked)
        }))
        .collect();

        let is_mac = cfg!(target_os = "macos");
        let alt_key = |arrow: &str| {
            if is_mac {
                format!("⌥{arrow}")
            } else {
                format!("Alt+{arrow}")
            }
        };
        let delete_hint = if is_mac { "⌦" } else { "Del" };

        let mut entries = vec![
            ui::MenuItem::new(
                item_choice(BookmarkChoice::Edit),
                strings.text("bookmarks.rename"),
            )
            .shortcut("F2")
            .disabled(locked)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::MoveUp),
                strings.text("bookmarks.moveUp"),
            )
            .shortcut(alt_key("↑"))
            .disabled(locked || !state.can_move_up)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::MoveDown),
                strings.text("bookmarks.moveDown"),
            )
            .shortcut(alt_key("↓"))
            .disabled(locked || !state.can_move_down)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::Indent),
                strings.text("bookmarks.nest"),
            )
            .shortcut(alt_key("→"))
            .disabled(locked || !state.can_indent)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::Outdent),
                strings.text("bookmarks.moveOut"),
            )
            .shortcut(alt_key("←"))
            .disabled(locked || !state.can_outdent)
            .into(),
            ui::MenuEntry::Separator,
            ui::MenuItem::new(
                item_choice(BookmarkChoice::AddSiblingAbove),
                strings.text("bookmarks.addSiblingAbove"),
            )
            .disabled(locked)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::AddSiblingBelow),
                strings.text("bookmarks.addSiblingBelow"),
            )
            .disabled(locked)
            .into(),
            ui::MenuItem::new(
                item_choice(BookmarkChoice::AddChild),
                strings.text("bookmarks.addChild"),
            )
            .disabled(locked || !state.can_add_child)
            .into(),
            ui::MenuEntry::Separator,
            ui::MenuEntry::BookmarkStyle {
                scope: None,
                toggles,
                swatches,
            },
            ui::MenuEntry::Separator,
            ui::MenuItem::new(
                item_choice(BookmarkChoice::Remove),
                if state.removed > 1 {
                    strings.count("bookmarks.deleteSelectedBookmarks", state.removed)
                } else {
                    strings.text("bookmarks.delete").to_owned()
                },
            )
            .shortcut(delete_hint)
            .danger()
            .disabled(locked)
            .into(),
        ];

        if state.styled > 1 {
            // Above the style rows, as the multi-selection scope line.
            if let Some(at) = entries
                .iter()
                .position(|entry| matches!(entry, ui::MenuEntry::BookmarkStyle { .. }))
            {
                let scope = strings.count("bookmarks.styleSelectedBookmarks", state.styled);
                entries.insert(at, ui::MenuEntry::Label(scope.into()));
            }
        }
        Some(entries)
    }

    pub(super) fn bookmark_keyboard_anchor(&self, window: &Window) -> Point<Pixels> {
        self.sidebar_bounds
            .get("sidebar-bookmarks")
            .map(|b| point(b.origin.x + px(24.), b.bottom() + px(60.)))
            .unwrap_or_else(|| {
                let s = window.viewport_size();
                point(px(120.), s.height * 0.35)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::tab::tests::editable_tab;
    use gpui::{Keystroke, Modifiers, TestAppContext};
    use std::fs;

    #[test]
    fn all_context_menu_i18n_keys_resolve_in_catalog() {
        let strings = Strings::new(crate::shell::catalog::language("en"));
        let keys = [
            "annotations.externalLink",
            "annotations.internalLink",
            "annotations.highlightLabel",
            "annotations.underlineLabel",
            "annotations.squiggleLabel",
            "annotations.strikeOutLabel",
            "annotations.annotationLabel",
            "annotations.popUpNoteLabel",
            "annotations.inlineNoteLabel",
            "annotations.imageLabel",
            "annotations.freehandLineLabel",
            "annotations.lineLabel",
            "annotations.arrowLabel",
            "annotations.rectangleLabel",
            "annotations.circleLabel",
            "annotations.polygonLabel",
            "annotationProperties.color",
            "bookmarks.addBookmark",
            "bookmarks.editBookmark",
            "bookmarks.rename",
            "bookmarks.moveUp",
            "bookmarks.moveDown",
            "bookmarks.nest",
            "bookmarks.moveOut",
            "bookmarks.addSiblingAbove",
            "bookmarks.addSiblingBelow",
            "bookmarks.addChild",
            "bookmarks.enableBold",
            "bookmarks.disableBold",
            "bookmarks.enableItalic",
            "bookmarks.disableItalic",
            "bookmarks.defaultColor",
            "bookmarks.setColor",
            "bookmarks.removeBookmark",
            "bookmarks.delete",
            "bookmarks.defaultPageTitle",
            "bookmarks.removed",
            "contextMenu.annotationMenu",
            "contextMenu.outlineMenu",
            "contextMenu.addNote",
            "contextMenu.addNoteHere",
            "contextMenu.addNoteToSelection",
            "contextMenu.copyTextToClipboard",
            "contextMenu.searchInDocument",
            "contextMenu.copyWithPageNumber",
            "contextMenu.citedPage",
            "contextMenu.citedPages",
            "contextMenu.openPopUpNote",
            "contextMenu.insertImage",
            "contextMenu.insertImageFromFile",
            "contextMenu.pasteImageFromClipboard",
            "contextMenu.deleteImage",
            "contextMenu.deleteStickyNote",
            "contextMenu.deleteHighlight",
            "contextMenu.deleteUnderline",
            "contextMenu.deleteStrikethrough",
            "contextMenu.deleteSquiggly",
            "contextMenu.deleteAnnotation",
            "contextMenu.highlight",
            "contextMenu.underline",
            "contextMenu.strikethrough",
            "contextMenu.squiggly",
            "textReview.paragraphs",
        ];
        for key in keys {
            let value = strings.text(key);
            assert_ne!(value, key, "i18n key {key:?} missing from desktop catalog");
        }
        assert_eq!(
            strings.count("contextMenu.annotationsSelected", 5),
            "5 annotations"
        );
        assert_eq!(
            strings.count("contextMenu.deleteAnnotations", 5),
            "Delete 5 annotations"
        );
    }

    #[test]
    fn every_offered_colour_has_its_own_name_in_every_language() {
        use crate::shell::catalog::LANGUAGES;
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for offered in [&ANNOTATION_COLOR_SWATCHES[..], &BOOKMARK_COLOR_PRESETS[..]] {
                let mut names = Vec::new();
                for &hex in offered {
                    let key = color_name(hex).expect("a name for every offered colour");
                    let name = strings.text(key);
                    assert_ne!(name, key, "{code} has no name for {hex}");
                    assert!(!names.contains(&name), "{code} calls two colours {name}");
                    names.push(name);
                }
            }
        }
    }

    #[test]
    fn a_kind_has_one_name_in_menu_list_and_tools_in_every_language() {
        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let text = |key| strings.text(key);
            assert_eq!(
                text("annotations.popUpNoteLabel"),
                text("annotations.stickyNoteLabel"),
                "{code}"
            );
            assert_eq!(
                text("annotations.inlineNoteLabel"),
                text("annotations.text"),
                "{code}"
            );
        }
    }

    #[test]
    fn context_menu_key_accepts_shift_f10_and_menu_key() {
        let make = |key: &str, modifiers: Modifiers| KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        assert!(is_context_menu_key(&make(
            "f10",
            Modifiers {
                shift: true,
                ..Default::default()
            }
        )));
        assert!(!is_context_menu_key(&make("f10", Modifiers::default())));
        assert!(is_context_menu_key(&make("menu", Modifiers::default())));
        assert!(is_context_menu_key(&make(
            "contextmenu",
            Modifiers::default()
        )));
    }

    #[gpui::test]
    fn canvas_menu_captures_point_across_fast_scroll_and_adds_note_at_captured_page(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("c3-fast-scroll", cx);
        let page1_bounds = cx
            .update(|_, cx| {
                view.read(cx)
                    .document
                    .as_ref()
                    .and_then(|d| d.text.placement(1))
                    .map(|p| p.bounds)
            })
            .expect("page 1 painted");
        let click_at = point(
            page1_bounds.origin.x + page1_bounds.size.width * 0.4,
            page1_bounds.origin.y + page1_bounds.size.height * 0.35,
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.canvas_context_menu(click_at, window, cx);
                assert!(viewer.controls.menu_open(cx));
                let names = viewer.controls.choices(cx);
                assert_eq!(
                    names,
                    [
                        "add-note-here",
                        "insert-image-from-file",
                        "paste-image-from-clipboard"
                    ]
                );
                // Fast scroll to page 4 while the context menu stays open.
                viewer.jump(4);
                assert_eq!(viewer.page, 4);
            });
        });
        // Trigger the captured AddNoteHere item via the open menu's value.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let choice = viewer
                    .controls
                    .menu_choice_matching(
                        |c| matches!(c, Choice::Canvas(CanvasChoice::AddNoteHere { .. })),
                        cx,
                    )
                    .expect("captured AddNoteHere");
                viewer.chosen(choice, window, cx);
                let draft = viewer.note_draft(cx).expect("sticky note draft opened");
                assert_eq!(
                    draft.page(),
                    1,
                    "AddNoteHere must land on captured page 1 even after scrolling to page 4"
                );
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_page_menu_searches_the_selected_words(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("menu-search-selection", cx);
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            let revision = view.read(cx).document.as_ref().unwrap().revision.clone();
            let requests = shared.update(cx, |doc, _| doc.search.observe_requests(&revision));
            view.update(cx, |viewer, cx| {
                let mut text = crate::viewport::find::tests::lines(&["one", "two"]);
                let at = point(px(22.), px(97.));
                text.begin(at, 2);
                viewer.document.as_mut().unwrap().text = text;
                viewer.canvas_context_menu(at, window, cx);
                let names = viewer.controls.choices(cx);
                assert_eq!(
                    names[..4],
                    [
                        "copy-selection",
                        "copy-selection-paragraphs",
                        "copy-selection-with-page",
                        "search-selection"
                    ]
                );
                let choice = viewer
                    .controls
                    .menu_choice_matching(
                        |c| matches!(c, Choice::Canvas(CanvasChoice::SearchSelection(_))),
                        cx,
                    )
                    .unwrap();
                viewer.chosen(choice, window, cx);
                assert_eq!(viewer.found().unwrap().query.text, "two");
            });
            assert!(requests().is_some());
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn open_menu_closes_when_documents_page_set_changes(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("c3-close-on-page-change", cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.page_menu(Some(2), point(px(40.), px(40.)), window, cx);
                assert!(viewer.controls.menu_open(cx));
            });
        });
        // Move pages in the shared document: the next rendered frame closes the stale menu.
        let moved = crate::history::pages::PageMap::move_pages(4, &[1], 3).unwrap();
        cx.update(|_, cx| shared.update(cx, |s, cx| s.commit_moved(moved, cx)));
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).controls.menu_open(cx),
                "open menu must close automatically after page-set change"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_context_menu_opens_directly_with_move_actions_and_mutates_target(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("c3-bookmark-menu", cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());
        let entry = |title: &str, page: u64| serde_json::json!({"title": title, "pageIndex": page, "items": []});
        shared.update(cx, |shared, cx| {
            if let Some(edits) = shared.edits.as_mut() {
                edits.import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(vec![
                        serde_json::json!({
                            "title": "First",
                            "pageIndex": 0,
                            "items": [
                                entry("Child A", 0),
                                entry("Child B", 1),
                                entry("Child C", 2),
                            ],
                        }),
                        entry("Second", 1),
                    ]),
                    ..Default::default()
                });
                cx.notify();
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                // Opens immediately with no edit mode toggle; a middle nested child enables all four moves.
                viewer.bookmark_context_menu(vec![0, 1], point(px(60.), px(120.)), window, cx);
                assert!(viewer.controls.menu_open(cx));
                let names = viewer.controls.choices(cx);
                assert_eq!(
                    &names[..10],
                    &[
                        "bookmark-edit",
                        "bookmark-move-up",
                        "bookmark-move-down",
                        "bookmark-indent",
                        "bookmark-outdent",
                        "bookmark-add-sibling-above",
                        "bookmark-add-sibling-below",
                        "bookmark-add-child",
                        "bookmark-toggle-bold",
                        "bookmark-toggle-italic",
                    ],
                    "bookmark menu must expose Rename, Move up/down, Nest, Move out, Add and Style: {names:?}"
                );
                assert_eq!(names.last().copied(), Some("bookmark-remove"));

                // Move availability matches tree position, and disabled moves are not selectable choices.
                let first_state = viewer.bookmark_menu_state(&[0]).expect("first");
                assert!(!first_state.can_move_up);
                assert!(first_state.can_move_down);
                assert!(!first_state.can_indent);
                assert!(!first_state.can_outdent);

                viewer.bookmark_context_menu(vec![1], point(px(60.), px(120.)), window, cx);
                let last_root_names = viewer.controls.choices(cx);
                assert!(last_root_names.contains(&"bookmark-move-up"));
                assert!(!last_root_names.contains(&"bookmark-move-down"));
                assert!(last_root_names.contains(&"bookmark-indent"));
                assert!(!last_root_names.contains(&"bookmark-outdent"));

                let second_state = viewer.bookmark_menu_state(&[1]).expect("second");
                assert!(second_state.can_move_up);
                assert!(!second_state.can_move_down);
                assert!(second_state.can_indent);
                assert!(!second_state.can_outdent);

                // Move up, move down, nest, and move out via menu choices.
                let second = viewer.bookmark_identity(&[1]).expect("second");
                viewer.apply_bookmark_choice(second, BookmarkChoice::MoveUp, window, cx);
                let moved = viewer.bookmark_identity(&[0]).expect("moved");
                viewer.apply_bookmark_choice(moved, BookmarkChoice::MoveDown, window, cx);
                let nested = viewer.bookmark_identity(&[1]).expect("nested");
                viewer.apply_bookmark_choice(nested, BookmarkChoice::Indent, window, cx);
                let child_state = viewer.bookmark_menu_state(&[0, 3]).expect("nested child");
                assert!(child_state.can_outdent);
                let child = viewer.bookmark_identity(&[0, 3]).expect("nested child");
                viewer.apply_bookmark_choice(child, BookmarkChoice::Outdent, window, cx);

                // Toggle bold, set color, add child (and commit), add sibling above (and commit), then delete.
                let target = viewer.bookmark_identity(&[0]).expect("target");
                viewer.apply_bookmark_choice(target, BookmarkChoice::ToggleBold, window, cx);
                let target = viewer.bookmark_identity(&[0]).expect("target");
                viewer.apply_bookmark_choice(
                    target,
                    BookmarkChoice::SetColor(Some("#1d4ed8")),
                    window,
                    cx,
                );
                let target = viewer.bookmark_identity(&[0]).expect("target");
                viewer.apply_bookmark_choice(target, BookmarkChoice::AddChild, window, cx);
                viewer.commit_inline_editors(window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let state = viewer.bookmark_menu_state(&[0]).expect("bookmark [0]");
                assert!(state.editable);
                assert!(state.bold);
                assert!(!state.italic);
                assert_eq!(state.color.as_deref(), Some("#1d4ed8"));
                assert!(
                    viewer.bookmark_menu_state(&[0, 3]).is_some(),
                    "added child bookmark must exist at [0, 3]"
                );

                let target = viewer.bookmark_identity(&[0]).expect("target");
                viewer.apply_bookmark_choice(target, BookmarkChoice::AddSiblingAbove, window, cx);
                viewer.commit_inline_editors(window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(
                    viewer.bookmark_menu_state(&[1]).is_some(),
                    "original bookmark must shift to [1] after AddSiblingAbove"
                );
                let target = viewer.bookmark_identity(&[0]).expect("target");
                viewer.apply_bookmark_choice(target, BookmarkChoice::Remove, window, cx);
            });
        });
        cx.run_until_parked();
        view.update(cx, |viewer, _| {
            assert!(
                viewer.bookmark_menu_state(&[2]).is_none(),
                "removing [0] leaves two root bookmarks"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_open_bookmark_menu_acts_on_its_own_bookmark_or_nothing(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("c3-bookmark-menu-stale", cx);
        let shared = cx.update(|_, cx| view.read(cx).shared().expect("shared").clone());
        let entry = |title: &str| serde_json::json!({"title": title, "pageIndex": 0, "items": []});
        let (a, b) = (entry("A"), entry("B"));
        shared.update(cx, |shared, cx| {
            shared.edits.as_mut().expect("edits").import_metadata(
                crate::history::metadata::Metadata {
                    bookmarks: Some(vec![a.clone(), b.clone()]),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });

        // Another view reorders, then deletes, the entry whose menu is open.
        for (later, left) in [(vec![b.clone(), a.clone()], "B"), (vec![b.clone()], "B")] {
            let remove = cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.bookmark_context_menu(vec![0], point(px(60.), px(120.)), window, cx);
                    viewer.controls.choice("bookmark-remove", cx)
                })
            });
            shared.update(cx, |shared, cx| {
                let edits = shared.edits.as_mut().expect("edits");
                let mut next = edits.metadata().clone();
                next.bookmarks = Some(later);
                edits.set_metadata(next).expect("metadata");
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.chosen(remove.expect("remove"), window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let edits = shared.read(cx).edits.as_ref().expect("edits");
                let items = edits.metadata().bookmarks.clone().expect("bookmarks");
                let titles: Vec<_> = items.iter().map(|i| i["title"].clone()).collect();
                assert_eq!(titles, [left]);
            });
            // Restore the starting list for the next round.
            shared.update(cx, |shared, cx| {
                let edits = shared.edits.as_mut().expect("edits");
                let mut next = edits.metadata().clone();
                next.bookmarks = Some(vec![a.clone(), b.clone()]);
                edits.set_metadata(next).expect("metadata");
                cx.notify();
            });
            cx.run_until_parked();
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn context_menu_paste_image_accepts_webp_and_places_at_clicked_page_and_point(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("context-paste-webp", cx);
        let mut webp = Vec::new();
        image::RgbaImage::from_pixel(64, 48, image::Rgba([16, 140, 220, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut webp),
                image::ImageFormat::WebP,
            )
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Webp,
            webp,
        )));

        let click_pdf = [180.0, 620.0];
        let (insert_choice, paste_choice) = cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let page_count = viewer.document.as_ref().unwrap().pages.len();
                assert!(page_count >= 2, "sample fixture should have >= 2 pages");
                viewer.page = 1;
                let generation = viewer.shown_generation();
                let insert = Choice::Canvas(CanvasChoice::InsertImageFromFile {
                    page: 2,
                    page_point: click_pdf,
                    generation,
                });
                let paste = Choice::Canvas(CanvasChoice::PasteImageFromClipboard {
                    page: 2,
                    page_point: click_pdf,
                    generation,
                });
                let _ = window;
                (insert, paste)
            })
        });
        assert_eq!(
            match &insert_choice {
                Choice::Canvas(c) => c.name(),
                _ => "",
            },
            "insert-image-from-file"
        );

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.chosen(paste_choice, window, cx);
            });
        });
        cx.run_until_parked();

        cx.read(|cx| {
            let viewer = view.read(cx);
            let draft = viewer
                .editor
                .image
                .as_ref()
                .expect("WebP clipboard paste must create placement draft");
            assert_eq!(
                draft.page_index, 1,
                "context-menu paste on page 2 must target page 2 even when current page is 1"
            );
            assert_eq!(draft.fields["image"]["mimeType"], "image/png");
            let page2 = viewer.document.as_ref().unwrap().pages[1];
            let frame = crate::pilot_edit::kinds::handles::Frame::of(draft, page2).unwrap();
            let [mx, my] = crate::pilot_edit::geometry::marker_point(page2, click_pdf);
            assert!(
                (frame.rect.left + frame.rect.width * 0.5 - mx).abs() < 1e-5
                    && (frame.rect.top + frame.rect.height * 0.5 - my).abs() < 1e-5,
                "pasted image must centre at clicked point ({mx}, {my}), got {:?}",
                frame.rect
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_colours_leave_the_menu_open(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("style-menu-annotation", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().expect("document").pages[0];
                let draft = crate::pilot_edit::NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let at = cx.debug_bounds("note-draft-pin").expect("pin").center();
        cx.simulate_input("note");
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.canvas_context_menu(at, window, cx))
        });
        cx.run_until_parked();
        let colour = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                let edits = viewer.document.as_ref().and_then(|d| d.edits.as_ref());
                edits.expect("edits").live().find_map(annotation_color)
            })
        };
        for (selector, hex, name) in [
            ("menu-swatch-1", "#ef4444", "Red"),
            ("menu-swatch-4", "#22c55e", "Green"),
        ] {
            let bounds = cx.debug_bounds(selector).expect("annotation swatches");
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
            assert_eq!(colour(cx).as_deref(), Some(hex));
            assert!(cx.update(|_, cx| view.read(cx).menu_open(cx)));
            let named = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                crate::ui::a11y_nodes(window)
                    .values()
                    .any(|node| node["aria"]["label"] == name && node["aria"]["toggled"] == "True")
            });
            assert!(named, "the chosen colour must be called {name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_context_menu_colour_recolors_clicked_mark_without_changing_armed_tool(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("style-menu-armed-tool", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().expect("document").pages[0];
                let draft = crate::pilot_edit::NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let at = cx.debug_bounds("note-draft-pin").expect("pin").center();
        cx.simulate_input("note");
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        cx.run_until_parked();

        // Arm the pen and give it a distinct blue colour before right-clicking the existing note.
        view.update(cx, |viewer, cx| {
            viewer.arm(crate::viewport::editor::Tool::Draw, cx);
            assert!(viewer.pick_color("#3b82f6", cx));
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.canvas_context_menu(at, window, cx))
        });
        cx.run_until_parked();

        let bounds = cx.debug_bounds("menu-swatch-4").expect("green swatch");
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();

        cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer
                .document
                .as_ref()
                .and_then(|d| d.edits.as_ref())
                .expect("edits");
            let note_color = edits.live().find_map(annotation_color);
            assert_eq!(
                note_color.as_deref(),
                Some("#22c55e"),
                "context-menu swatch must recolour the clicked annotation even while a tool is armed"
            );
            assert_eq!(
                viewer.editor.tool,
                Some(crate::viewport::editor::Tool::Draw),
                "context-menu recolour must leave the armed tool in hand"
            );
            let styles = &cx.global::<Settings>().active.annotation_styles;
            assert_eq!(
                styles.ink_color.as_deref(),
                Some("#3b82f6"),
                "context-menu recolour must not overwrite the armed pen colour"
            );
            assert_eq!(
                styles.shape_color.as_deref(),
                Some("#3b82f6"),
                "context-menu recolour must not overwrite the shared shape colour"
            );
            assert!(viewer.menu_open(cx));
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn locked_annotation_and_bookmark_menus_keep_items_disabled(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("locked-menus-grey", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().expect("document").pages[0];
                let draft = crate::pilot_edit::NoteDraft::sticky(0, page, [120., 620.], "#f59e0b");
                viewer.open_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let click_at = cx.debug_bounds("note-draft-pin").expect("pin").center();
        cx.simulate_input("note");
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.commit_note(window, cx)));
        cx.run_until_parked();

        // Replace the committed note with an identical readOnly copy and add a bookmark.
        view.update(cx, |viewer, cx| {
            let mut edits = viewer
                .document
                .as_ref()
                .and_then(|d| d.edits.as_ref())
                .expect("edits")
                .clone();
            let note = edits.live().next().expect("committed note").clone();
            let mut fields = note.fields.clone();
            fields.insert("readOnly".into(), serde_json::Value::Bool(true));
            edits.remove(&note.identity.id).unwrap();
            edits
                .create(
                    Kind::Note,
                    note.page_index,
                    serde_json::Value::Object(fields),
                )
                .unwrap();
            edits.import_metadata(crate::history::metadata::Metadata {
                bookmarks: Some(vec![serde_json::json!({
                    "title": "Chapter 1",
                    "pageIndex": 0,
                    "items": []
                })]),
                ..Default::default()
            });
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();

        // Read-only annotation keeps its colour swatches and Delete item, both disabled.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.canvas_context_menu(click_at, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("menu-swatch-0").is_some(),
            "read-only annotation must keep colour swatches visible"
        );
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            let enabled = viewer.controls.choices(cx);
            assert!(
                !enabled.contains(&"set-annotation-color"),
                "read-only colour swatches must be disabled: {enabled:?}"
            );
            assert!(
                !enabled.contains(&"delete-annotation"),
                "read-only Delete item must be disabled: {enabled:?}"
            );
            let delete_label = cx
                .global::<Settings>()
                .active
                .strings
                .text("contextMenu.deleteStickyNote")
                .to_owned();
            let has_delete = crate::ui::a11y_nodes(window)
                .values()
                .any(|node| node["aria"]["label"] == delete_label);
            assert!(
                has_delete,
                "read-only annotation menu must still show Delete item ({delete_label})"
            );
            let tree = window.debug_a11y_tree_json().unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert!(
                tree.contains(strings.text("errors.annotation.lockedNote")),
                "locked note menu must explain locked note: {tree}"
            );
            assert!(
                !tree.contains(strings.text("annotations.readOnlyBorderStyle")),
                "locked note menu must not blame label border style: {tree}"
            );
        });

        // Locked PDF bookmark still opens its menu with all items disabled.
        view.update(cx, |viewer, cx| {
            if let Some(edits) = viewer.document.as_mut().and_then(|d| d.edits.as_mut()) {
                edits.set_paging(true);
            }
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
                let entries = viewer
                    .bookmark_menu_entries(&[0], cx)
                    .expect("locked PDF bookmark must still return menu entries");
                assert!(entries.iter().all(|entry| match entry {
                    ui::MenuEntry::Item(item) => item.disabled,
                    ui::MenuEntry::BookmarkStyle {
                        toggles, swatches, ..
                    } => {
                        toggles.iter().all(|t| t.disabled) && swatches.iter().all(|s| s.disabled)
                    }
                    ui::MenuEntry::Separator | ui::MenuEntry::Label(_) => true,
                    _ => true,
                }));
            });
        });
        let _ = fs::remove_dir_all(dir);
    }
}
