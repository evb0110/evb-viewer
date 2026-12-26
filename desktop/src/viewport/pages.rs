//! Page operations from a view (M18, section 9.2): the page list's selection, the commands that act on
//! it (Electron's page context menu and selection bar), and the reading position each view keeps through
//! an operation's page-identity delta. The operation itself belongs to the shared document.
use super::{
    Source, Viewer,
    agent::PageReceipt,
    controls::{AfterOcr, Choice},
};
use crate::{
    engine::Error,
    history::pages::PageMap,
    layout::{self, PageBox},
    pilot_edit::{CropMirror, Margins, PageOp, Paged, extract_name},
    shell::{
        catalog::Command,
        commands::{Action, Focus, Origin},
        menu_icons,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, ToastAction, ToastItem, ToastLifetime, ToastTone},
};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, Modifiers, MouseButton, Pixels, Role, Window, div,
    point, prelude::*, px, size, svg,
};
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static PAGE_OP_NOTICE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Summary of a completed delete, move, or rotate page operation for the Undo toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageOpSummary {
    Deleted(usize),
    Moved(usize),
    Rotated(usize),
}

impl PageOpSummary {
    pub(super) fn from_op(op: &PageOp) -> Option<Self> {
        match op {
            PageOp::Delete { pages } if !pages.is_empty() => Some(Self::Deleted(pages.len())),
            PageOp::Move { pages, .. } if !pages.is_empty() => Some(Self::Moved(pages.len())),
            PageOp::Rotate { pages, .. } if !pages.is_empty() => Some(Self::Rotated(pages.len())),
            _ => None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Deleted(_) => "pageOps.deletedDone",
            Self::Moved(_) => "pageOps.movedDone",
            Self::Rotated(_) => "pageOps.rotatedDone",
        }
    }

    fn count(self) -> usize {
        match self {
            Self::Deleted(count) | Self::Moved(count) | Self::Rotated(count) => count,
        }
    }
}

/// Active completion toast state for a page delete, move, or rotate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PageOpNotice {
    pub(super) seq: u64,
    pub(super) summary: PageOpSummary,
    /// `PilotEdit::content()` immediately after this operation committed.
    pub(super) after: u64,
}

/// The page list's selection: one-based pages, the page a Shift range starts from and the page at its
/// moving end. Its one writer
/// after a change of the bytes is the view's reopen, which carries it through the change's page map
/// (`follow`), whichever view or Undo made the change.
#[derive(Default)]
pub(super) struct Selection {
    pub pages: BTreeSet<usize>,
    anchor: Option<usize>,
    end: Option<usize>,
}

impl Selection {
    /// A click on `page` of `count` with `modifiers`: the platform's primary modifier toggles it, Shift
    /// takes the range from the last page clicked, a plain click selects nothing (it goes to the page).
    pub fn click(&mut self, page: usize, modifiers: Modifiers) {
        let toggle = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if modifiers.shift {
            let from = self.anchor.unwrap_or(page);
            self.pages = (from.min(page)..=from.max(page)).collect();
        } else if toggle {
            if !self.pages.remove(&page) {
                self.pages.insert(page);
            }
            self.anchor = Some(page);
        } else {
            self.pages.clear();
            self.anchor = Some(page);
        }
        self.end = Some(page);
    }

    /// Shift with an arrow: moves the end of the range by one page of `count` and returns it. Without
    /// a selection the range starts from the page `current`.
    pub fn extend(&mut self, current: usize, forward: bool, count: usize) -> usize {
        let (anchor, end) = match (self.pages.first(), self.pages.last()) {
            (Some(&first), Some(&last)) => (self.anchor.unwrap_or(first), self.end.unwrap_or(last)),
            _ => (current, current),
        };
        let end = if forward {
            end + 1
        } else {
            end.saturating_sub(1)
        }
        .clamp(1, count.max(1));
        self.pages = (anchor.min(end)..=anchor.max(end)).collect();
        self.anchor = Some(anchor);
        self.end = Some(end);
        end
    }

    /// Toggles one-based `page` via its checkbox without clearing other selected pages.
    pub fn toggle(&mut self, page: usize) {
        if !self.pages.remove(&page) {
            self.pages.insert(page);
        }
        self.anchor = Some(page);
        self.end = Some(page);
    }

    /// Selects exactly the pages `first..=last`, or none.
    pub fn set_range(&mut self, range: Option<(u32, u32)>) {
        let pages: BTreeSet<usize> = range
            .map(|(first, last)| (first as usize..=last as usize).collect())
            .unwrap_or_default();
        if pages != self.pages {
            self.anchor = pages.first().copied();
            self.end = pages.last().copied();
            self.pages = pages;
        }
    }

    /// Selects every page `1..=count` (SB-T9).
    pub fn select_all(&mut self, count: usize) {
        self.pages = (1..=count).collect();
        self.anchor = (count > 0).then_some(1);
        self.end = (count > 0).then_some(count);
    }

    /// Inverts the selection across `1..=count` (SB-T9).
    pub fn invert(&mut self, count: usize) {
        self.pages = (1..=count)
            .filter(|page| !self.pages.contains(page))
            .collect();
        self.anchor = self.pages.first().copied();
        self.end = self.pages.last().copied();
    }

    /// Clears the selection (SB-T9 / selection bar Deselect).
    pub fn clear(&mut self) {
        self.pages.clear();
        self.anchor = None;
        self.end = None;
    }

    /// The same pages after a change of the bytes: each where `map` put it. A page the change removed
    /// leaves the selection (Electron's `remapSelectedPages`).
    pub fn follow(&mut self, map: &PageMap) {
        let place = |page: usize| {
            let page = u32::try_from(page.checked_sub(1)?).ok()?;
            map.map(page).map(|page| page as usize + 1)
        };
        self.pages = self.pages.iter().filter_map(|&page| place(page)).collect();
        self.anchor = self.anchor.and_then(place);
        self.end = self.end.and_then(place);
    }
}

/// The pages a page command acts on, zero-based, and the generation of the document's bytes this view
/// showed when they were chosen. The shared document refuses them once another generation is current,
/// so a command list left open over a change, or a view that has not read another view's change yet,
/// changes nothing instead of the pages that now sit at those places.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Targets {
    pub pages: Vec<u32>,
    pub generation: u64,
}

impl Viewer {
    /// The page list's selection without falling back to the current page (global Pages menu).
    pub(super) fn selected_page_targets(&self) -> Targets {
        let count = self.pages().len();
        let pages = self
            .rail
            .selection
            .pages
            .iter()
            .filter(|page| (1..=count).contains(*page))
            .map(|page| *page as u32 - 1)
            .collect();
        Targets {
            pages,
            generation: self.shown_generation(),
        }
    }

    /// What a page command acts on: the page list's selection, else the current page.
    pub(super) fn page_targets(&self) -> Targets {
        let mut targets = self.selected_page_targets();
        let count = self.pages().len();
        if targets.pages.is_empty() && count > 0 {
            targets.pages.push(self.page.clamp(1, count) as u32 - 1);
        }
        targets
    }

    /// What a page command started on one-based `page` acts on (a right-click or a drag there): the
    /// selection when it holds that page, else that page alone (`resolveThumbnailContextMenuSelection`).
    pub(super) fn page_targets_at(&self, page: usize) -> Targets {
        if self.rail.selection.pages.contains(&page) || !(1..=self.pages().len()).contains(&page) {
            return self.page_targets();
        }
        Targets {
            pages: vec![page as u32 - 1],
            generation: self.shown_generation(),
        }
    }

    /// Stable's page menu (`PdfPageContextMenu.vue`) for `targets`: the pages it acts on, then the
    /// page commands, each acting on `targets` as they are now (T1).
    pub(super) fn page_menu_entries(
        &self,
        targets: Targets,
        focus: Focus,
        cx: &gpui::App,
    ) -> Vec<ui::MenuEntry<Choice>> {
        use Action::*;
        let strings = &cx.global::<Settings>().active.strings;
        let label = |page: u32| {
            let page = page as usize + 1;
            self.document
                .as_ref()
                .and_then(|doc| doc.labels.label(page))
                .unwrap_or_else(|| page.to_string())
        };
        let title = match targets.pages[..] {
            [] => return Vec::new(),
            [page] => strings
                .text("pageOps.pageTarget")
                .replace("{page}", &format!("\u{2068}{}\u{2069}", label(page))),
            _ => strings.count("pageOps.pagesSelected", targets.pages.len()),
        };
        let row = |action: Action, focus: Focus| -> ui::MenuEntry<Choice> {
            let state = action.state(focus);
            let mut item = ui::MenuItem::new(
                Choice::Command {
                    action,
                    target: state.target,
                    pages: Some(targets.clone()),
                },
                strings.text(action.descriptor().1),
            )
            .icon(menu_icons::icon(action))
            .disabled(!state.enabled);
            if action == DeletePages {
                item = item.danger();
            }
            item.into()
        };
        // The File menu's image export, named as in Stable's page menu.
        let export = ExportImages.state(focus);
        let mut entries = vec![
            ui::MenuEntry::Label(title.into()),
            row(DeletePages, focus),
            row(ExtractPages, focus),
            ui::MenuItem::new(
                Choice::Command {
                    action: ExportImages,
                    target: export.target,
                    pages: Some(targets.clone()),
                },
                strings.text("pageOps.exportPages"),
            )
            .icon(menu_icons::icon(ExportImages))
            .disabled(!export.enabled)
            .into(),
            ui::MenuEntry::Separator,
            row(RotatePagesClockwise, focus),
            row(RotatePagesCounterclockwise, focus),
            ui::MenuEntry::Separator,
            row(InsertPagesBefore, focus),
            row(InsertPagesAfter, focus),
            row(
                if focus.whiteboard {
                    AddWhiteboardPage
                } else {
                    InsertBlankPage
                },
                focus,
            ),
        ];
        // One page: Reset when it is the opening page, else Set it.
        if let [page] = targets.pages[..] {
            let here = Focus {
                here: page,
                ..focus
            };
            let opening = focus.opening.flatten() == Some(page);
            entries.push(ui::MenuEntry::Separator);
            entries.push(row(
                if opening {
                    ResetOpeningPage
                } else {
                    SetOpeningPage
                },
                here,
            ));
        }
        entries
    }

    /// Whether pages chosen on the bytes of `generation` still name the same pages. When they do not,
    /// the view says so and the caller does nothing (T3). The shared document holds the check, as it
    /// does for a page operation.
    pub(super) fn targets_current(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        let refused = self
            .shared()
            .and_then(|shared| shared.read(cx).current(generation).err());
        let Some(error) = refused else {
            return true;
        };
        // What the view shows changes: the next settled frame is a new rest.
        self.rested = false;
        self.editor.feedback_key("errors.pageOps.changed");
        self.record(json!({"event": "pages-changed-refused", "code": error.code}));
        cx.notify();
        false
    }

    pub(super) fn pdf_pages(&self) -> Option<Arc<[PageBox]>> {
        let document = self.document.as_ref()?;
        matches!(document.source, Source::Pdf(_)).then(|| document.pages.as_slice().into())
    }

    /// Runs `op`, chosen on the bytes of `generation`, through the shared document; every view reads the
    /// result where its pages went.
    pub(super) fn run_page_op(&mut self, op: PageOp, generation: u64, cx: &mut Context<Self>) {
        self.run_page_op_for(op, generation, None, cx);
    }

    /// `run_page_op`, answering `agent` with this operation's own end.
    pub(super) fn run_page_op_for(
        &mut self,
        op: PageOp,
        generation: u64,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            return;
        }
        // Callers finish an open note first. One opened since then still names its page by number.
        if self.editor.composing() {
            let error = Error::new("busy", "pageOps.operationInProgress");
            self.page_op_failed(op.name(), &error, cx);
            return;
        }
        let (Some(shared), Some(pages)) = (self.shared().cloned(), self.pdf_pages()) else {
            return;
        };
        if self.ocr_reading(cx) {
            return self.ask_after_ocr(AfterOcr::Pages(op, generation, agent), cx);
        }
        let name = op.name();
        let summary = PageOpSummary::from_op(&op);
        let owner = shared.entity_id();
        let mut event = json!({"event": "page-operation", "operation": name,
            "pages": op.pages().iter().map(|page| page + 1).collect::<Vec<_>>()});
        if let PageOp::Insert { after, .. } = &op {
            event["after"] = json!(after);
        }
        if let PageOp::Crop {
            mirror: CropMirror::OppositeFrom { reference_page },
            ..
        } = &op
        {
            event["mirrorReference"] = json!(reference_page + 1);
        }
        self.record(event);
        let started = shared.update(cx, |shared, cx| shared.run_pages(op, pages, generation, cx));
        let task = match started {
            Ok(task) => task,
            Err(error) => {
                self.page_op_failed(name, &error, cx);
                return;
            }
        };
        self.editor.feedback_key("pageOps.operationInProgress");
        cx.notify();
        let document = shared.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // The document took it or not, whatever became of this view.
            if let Some(receipt) = agent
                && let Ok(Paged::Done { change, .. }) = &result
            {
                document.update(cx, |document, cx| document.changed_by_agent(generation, cx));
                receipt.committed(*change);
            }
            let _ = this.update(cx, |viewer, cx| {
                if viewer.shared().map(|doc| doc.entity_id()) != Some(owner) {
                    return;
                }
                viewer.finish_page_op(name, summary, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn finish_page_op(
        &mut self,
        name: &'static str,
        summary: Option<PageOpSummary>,
        result: Result<Paged, Error>,
        cx: &mut Context<Self>,
    ) {
        match result {
            // The selection follows its pages when this view reads the new bytes.
            Ok(Paged::Done { text_lost, change }) => {
                self.editor.feedback_key("");
                self.controls.page_op_notice = summary.map(|summary| PageOpNotice {
                    seq: PAGE_OP_NOTICE_SEQ.fetch_add(1, Ordering::Relaxed),
                    summary,
                    after: change.after,
                });
                if !text_lost.is_empty() {
                    cx.emit(super::TabEvent::DjvuTextLost(text_lost));
                }
                self.record(json!({"event": "page-operation-done", "operation": name}));
            }
            Ok(Paged::Equalized { changed: true, .. }) => {
                self.editor.feedback_key("");
                self.controls.page_op_notice = None;
                self.record(json!({"event": "page-operation-done", "operation": name}));
            }
            Ok(Paged::Unchanged | Paged::Equalized { changed: false, .. }) => {
                self.editor.feedback_key("");
                self.record(json!({"event": "page-operation-unchanged", "operation": name}));
            }
            Err(error) => self.page_op_failed(name, &error, cx),
        }
    }

    /// Whether clicking Undo on the page-operation toast is guaranteed to undo that operation now.
    /// Never promises an Undo button while saving, composing a note or picture, editing in Text
    /// Review, reopening, showing a modal dialog, or running another operation.
    fn page_op_undo_ready(&self, after: u64, cx: &App) -> bool {
        if !crate::application::update::accepting(cx)
            || self.keeping_start_while_opening(cx)
            || self.reopening()
            || matches!(self.status, super::Status::Opening)
            || self.editor.busy()
            || self.editor.composing()
            || self.editor.image.is_some()
            || self.review_open()
            || self.scan_open()
            || self.controls.picker_open()
            || self.controls.dialog_kind().is_some()
            || self.converting()
        {
            return false;
        }
        let Some((document, view_edits)) = self.edit_snapshot() else {
            return false;
        };
        if !matches!(document.source, Source::Pdf(_)) {
            return false;
        }
        let Some(shared) = self.shared().map(|shared| shared.read(cx)) else {
            return false;
        };
        let Some(shared_edits) = shared.edits.as_ref() else {
            return false;
        };
        !shared.saving
            && !shared.paging
            && !shared.has_open_note()
            && !shared.has_open_picture()
            && shared_edits.content() == after
            && shared_edits.can_undo()
            && shared_edits.editable()
            && view_edits.content() == after
            && view_edits.can_undo()
            && view_edits.editable()
    }

    pub(in crate::viewport) fn page_op_toast(
        &self,
        tab_id: &str,
        viewer: &Entity<Viewer>,
        cx: &App,
    ) -> Option<ToastItem> {
        let notice = self.controls.page_op_notice?;
        let edits = self
            .shared()
            .and_then(|shared| shared.read(cx).edits.as_ref())?;
        if edits.content() != notice.after {
            return None;
        }
        let seq = notice.seq;
        let after = notice.after;
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.count(notice.summary.key(), notice.summary.count());
        let dismiss_weak = viewer.downgrade();
        let expire_weak = viewer.downgrade();
        let mut item = ToastItem::new(
            format!("viewer-page-op-{tab_id}"),
            ToastTone::Success,
            title,
        )
        .revision(seq)
        .lifetime(ToastLifetime::SavedFile)
        .on_dismiss(move |_, cx| {
            let _ = dismiss_weak.update(cx, |viewer, cx| {
                if viewer
                    .controls
                    .page_op_notice
                    .is_some_and(|current| current.seq == seq)
                {
                    viewer.controls.page_op_notice = None;
                    cx.notify();
                }
            });
        })
        .on_expire(move |cx| {
            let _ = expire_weak.update(cx, |viewer, cx| {
                if viewer
                    .controls
                    .page_op_notice
                    .is_some_and(|current| current.seq == seq)
                {
                    viewer.controls.page_op_notice = None;
                    cx.notify();
                }
            });
        });
        if self.page_op_undo_ready(after, cx) {
            let undo_label = strings.text("menu.undo").to_owned();
            let undo_weak = viewer.downgrade();
            item = item.action(
                ToastAction::new("page-op-undo", undo_label, move |window, cx| {
                    let _ = undo_weak.update(cx, |viewer, cx| {
                        let still_current = viewer
                            .controls
                            .page_op_notice
                            .is_some_and(|current| current.seq == seq && current.after == after);
                        if !still_current {
                            return;
                        }
                        if !viewer.page_op_undo_ready(after, cx) {
                            if viewer
                                .shared()
                                .and_then(|shared| shared.read(cx).edits.as_ref())
                                .is_none_or(|edits| edits.content() != after || !edits.can_undo())
                            {
                                viewer.controls.page_op_notice = None;
                            }
                            cx.notify();
                            return;
                        }
                        let target = viewer.document.as_ref().map(|doc| doc.id);
                        if Action::Reader(Command::Undo)
                            .state(viewer.focus_state(window, cx))
                            .enabled
                        {
                            viewer.controls.page_op_notice = None;
                            viewer.dispatch(
                                Action::Reader(Command::Undo),
                                Origin::Toolbar,
                                target,
                                window,
                                cx,
                            );
                        } else {
                            cx.notify();
                        }
                    });
                })
                .icon("ph:arrow-u-up-left"),
            );
        }
        Some(item)
    }

    pub(super) fn page_op_failed(
        &mut self,
        name: &'static str,
        error: &Error,
        cx: &mut Context<Self>,
    ) {
        let detail = format!("[{}] {}", error.code, error.message);
        if !matches!(error.code.as_str(), "busy" | "stale") {
            crate::app_log::error(&format!("page operation '{name}' refused: {detail}"));
        }
        match error.code.as_str() {
            // A refusal names its catalog key.
            "busy" if error.message == "errors.pageOps.prepare" => {
                self.editor.feedback_key("errors.pageOps.prepare")
            }
            "busy" if error.message == "annotations.inventoryIncompleteDocumentParseFailure" => {
                self.editor
                    .feedback_key("annotations.inventoryIncompleteDocumentParseFailure")
            }
            "busy" => self.editor.feedback_key("pageOps.operationInProgress"),
            "stale" => self.editor.feedback_key("errors.pageOps.changed"),
            "note" => self
                .editor
                .feedback_error("errors.annotation.finishNote", error),
            "picture" => self
                .editor
                .feedback_error("errors.annotation.finishPicture", error),
            "revision" => self.editor.feedback_error("errors.pageOps.changed", error),
            _ if error.message.contains("Cannot delete all pages") => self
                .editor
                .feedback_key_with_detail("errors.pageOps.deleteAll", detail),
            _ if error.user_reason == Some(crate::engine::UserReason::ChangeUncertain) => self
                .editor
                .feedback_error("errors.pageOps.uncertain", error),
            // Every other refusal comes before the store took the new pages.
            _ => self.editor.feedback_unchanged(
                match name {
                    "rotate" => "errors.pageOps.rotate",
                    "delete" => "errors.pageOps.delete",
                    "reorder" => "errors.pageOps.reorder",
                    "insert" => "errors.pageOps.insertFile",
                    "crop" => "errors.pageOps.crop",
                    "removeCrop" => "errors.pageOps.removeCrop",
                    "equalizeSizes" => "errors.pageOps.equalizeSizes",
                    _ => "errors.pageOps.extract",
                },
                Some(detail),
            ),
        }
        self.record(json!({"event": "page-operation-refused", "operation": name,
            "code": error.code}));
        cx.notify();
    }

    pub(super) fn rotate_pages(
        &mut self,
        clockwise: bool,
        targets: Targets,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        let Targets { pages, generation } = targets;
        let angle = if clockwise { 90 } else { 270 };
        self.run_page_op_for(PageOp::Rotate { pages, angle }, generation, agent, cx);
    }

    pub(super) fn delete_pages(
        &mut self,
        targets: Targets,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        let Targets { pages, generation } = targets;
        self.run_page_op_for(PageOp::Delete { pages }, generation, agent, cx);
    }

    /// Moves the targets one place up or down, as Alt+Up and Alt+Down in the page list do. A selection
    /// already at the edge stays.
    pub(super) fn move_pages_by(&mut self, down: bool, targets: Targets, cx: &mut Context<Self>) {
        let Targets { pages, generation } = targets;
        let count = self.pages().len() as u32;
        let (Some(&first), Some(&last)) = (pages.first(), pages.last()) else {
            return;
        };
        let insert_at = if down {
            if last + 1 >= count {
                return;
            }
            last + 2
        } else {
            if first == 0 {
                return;
            }
            first - 1
        };
        // The moved pages stay selected where they land, so the next press moves them again; the
        // selection and the current page follow by themselves.
        self.run_page_op(PageOp::Move { pages, insert_at }, generation, cx);
    }

    /// A drag in the page list dropped the targets before original page `insert_at` (zero-based).
    pub(super) fn drop_pages(
        &mut self,
        targets: Targets,
        insert_at: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Targets { pages, generation } = targets;
        let unchanged = PageMap::move_pages(self.pages().len() as u32, &pages, insert_at)
            .is_ok_and(|map| map == PageMap::identity(self.pages().len() as u32));
        if !unchanged {
            self.after_note(window, cx, move |viewer, _, cx| {
                viewer.run_page_op(PageOp::Move { pages, insert_at }, generation, cx);
            });
        }
    }

    pub(super) fn crop_pages(
        &mut self,
        pages: Vec<u32>,
        margins: Option<Margins>,
        mirror: CropMirror,
        generation: u64,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        let op = match margins {
            Some(margins) => PageOp::Crop {
                pages,
                margins,
                mirror,
            },
            None => PageOp::RemoveCrop { pages },
        };
        self.run_page_op_for(op, generation, agent, cx);
    }

    /// Insert Pages Before or After: a PDF from the picker goes before the first target or after the
    /// last one.
    pub(super) fn insert_pages(&mut self, before: bool, targets: Targets, cx: &mut Context<Self>) {
        let Targets { pages, generation } = targets;
        let after = if before {
            pages.first().copied().unwrap_or(0)
        } else {
            pages.last().map_or(0, |page| page + 1)
        };
        self.insert_pages_at(after, before, generation, None, cx);
    }

    /// Inserts dropped files directly after the first `after` pages of the bytes of
    /// `generation` (ED-31, SB-T9). Returns `true` when the files were accepted.
    pub(super) fn insert_files_at(
        &mut self,
        after: u32,
        sources: Vec<std::path::PathBuf>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.busy()
            || sources.is_empty()
            || !sources
                .iter()
                .all(|path| crate::pilot_edit::combine::combinable(path))
        {
            return false;
        }
        self.after_note(window, cx, move |viewer, _, cx| {
            viewer.run_page_op(PageOp::Insert { after, sources }, generation, cx);
        });
        true
    }

    pub(super) fn sync_whiteboard_flow(&self, cx: &gpui::App) {
        self.layout_cache.borrow_mut().set_trailing_height(
            if self.document.is_some() && self.is_whiteboard(cx) {
                layout::WHITEBOARD_STRIP_HEIGHT + layout::GUTTER
            } else {
                0.
            },
        );
    }

    pub(super) fn whiteboard_strip_bounds(
        &self,
        area: Bounds<Pixels>,
        cx: &gpui::App,
    ) -> Option<Bounds<Pixels>> {
        if !self.is_whiteboard(cx) || (!self.continuous && self.row().1 != self.pages().len()) {
            return None;
        }
        let geometry = self.geometry.as_ref()?;
        let page = geometry.page_rects.last()?;
        let row = geometry.rows.last()?;
        let left = area.origin.x + px((page.left - self.scroll.left) as f32);
        let right = left + px(page.width as f32);
        let top = area.origin.y
            + px((row.rect.top + row.rect.height + layout::GUTTER - self.scroll.top) as f32);
        let height = px(layout::WHITEBOARD_STRIP_HEIGHT as f32);
        let left = left.max(area.left());
        let right = right.min(area.right());
        (right > left && top < area.bottom() && top + height > area.top())
            .then(|| Bounds::new(point(left, top), size(right - left, height)))
    }

    pub(super) fn whiteboard_strip(
        &self,
        area: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bounds = self.whiteboard_strip_bounds(area, cx)?;
        let settings = &cx.global::<Settings>().active;
        let theme = Theme::new(settings.dark);
        let label = settings
            .strings
            .text("annotations.addWhiteboardPage")
            .to_owned();
        let enabled = Action::AddWhiteboardPage
            .state(self.focus_state(window, cx))
            .enabled;
        let mut strip = div()
            .id("whiteboard-add-page")
            .debug_selector(|| "whiteboard-add-page".into())
            .role(Role::Button)
            .aria_label(label.clone())
            .size_full()
            .overflow_hidden()
            .cursor_default()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted)
            .bg(theme.canvas)
            .when(enabled, |el| {
                el.keyboard_control(theme).hover(|s| s.bg(theme.hover))
            })
            .when(!enabled, |el| {
                el.opacity(0.45)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |viewer, _, window, cx| {
                cx.stop_propagation();
                if enabled {
                    viewer.run_action(Action::AddWhiteboardPage, Origin::Toolbar, window, cx);
                }
            }))
            .child(
                svg()
                    .path("ph:plus")
                    .size(px(16.))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(label)
            .into_any_element();
        strip.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        Some(strip)
    }

    /// Appends one blank A4 portrait page to a whiteboard through the standard
    /// page-insertion path, so the addition is one undoable edit (`PdfAnnotationsPanel.vue`).
    pub(super) fn add_whiteboard_page(&mut self, cx: &mut Context<Self>) {
        if !self.is_whiteboard(cx) {
            return;
        }
        let Some(pages) = self.pdf_pages() else {
            return;
        };
        let after = pages.len() as u32;
        let generation = self.shown_generation();
        let size = (
            f64::from(crate::whiteboard::A4_PORTRAIT_WIDTH),
            f64::from(crate::whiteboard::A4_PORTRAIT_HEIGHT),
        );
        self.insert_blank_page_at(after, size, generation, true, cx);
    }

    /// Inserts one blank page into any editable PDF, matching the visible size of the
    /// reference page right before the insertion point (or page 1 / A4 if empty).
    pub(super) fn insert_blank_page(&mut self, targets: Option<Targets>, cx: &mut Context<Self>) {
        let Some(pages) = self.pdf_pages() else {
            return;
        };
        let total = pages.len() as u32;
        let targets = match targets {
            Some(targets) => {
                if !self.targets_current(targets.generation, cx) {
                    return;
                }
                targets
            }
            None => self.page_targets(),
        };
        let after = targets
            .pages
            .last()
            .map_or(self.page as u32, |page| page + 1)
            .min(total);
        let generation = targets.generation;
        let reference = pages
            .get(after.saturating_sub(1) as usize)
            .or_else(|| pages.first());
        let size = blank_page_size(reference);
        self.insert_blank_page_at(after, size, generation, false, cx);
    }

    /// Shared owner for blank-page insertion (both ordinary PDFs and whiteboards).
    pub(super) fn insert_blank_page_at(
        &mut self,
        after: u32,
        size: (f64, f64),
        generation: u64,
        whiteboard: bool,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() || !self.editable() {
            return;
        }
        let (Some(shared), Some(pages)) = (self.shared().cloned(), self.pdf_pages()) else {
            return;
        };
        if self.reopening()
            || shared.read(cx).pages_blocked().is_some()
            || shared.read(cx).current(generation).is_err()
        {
            return;
        }
        if self.ocr_reading(cx) {
            return self.ask_after_ocr(
                AfterOcr::BlankPage {
                    after,
                    size,
                    generation,
                    whiteboard,
                },
                cx,
            );
        }
        let scratch = match crate::engine::Scratch::create() {
            Ok(scratch) => scratch,
            Err(error) => {
                self.editor
                    .feedback_unchanged("errors.pageOps.insert", Some(error.to_string()));
                cx.notify();
                return;
            }
        };
        let temp_path = scratch.path().join("blank-page.pdf");
        if let Err(error) = std::fs::write(
            &temp_path,
            crate::whiteboard::build_blank_pdf_with_size(1, size.0, size.1),
        ) {
            self.editor
                .feedback_unchanged("errors.pageOps.insert", Some(error.to_string()));
            cx.notify();
            return;
        }
        let op = PageOp::Insert {
            after,
            sources: vec![temp_path],
        };
        let name = op.name();
        let owner = shared.entity_id();
        let mut event = json!({
            "event": "page-operation",
            "operation": name,
            "pages": [],
            "after": after,
            "blank": true,
        });
        if whiteboard {
            event["whiteboard"] = json!(true);
        }
        self.record(event);
        let started = shared.update(cx, |shared, cx| shared.run_pages(op, pages, generation, cx));
        let task = match started {
            Ok(task) => task,
            Err(error) => {
                if !matches!(error.code.as_str(), "busy" | "stale") {
                    self.page_op_failed(name, &error, cx);
                }
                return;
            }
        };
        self.tab.blank_insert = Some((generation, after));
        self.editor.feedback_key("pageOps.operationInProgress");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _scratch = scratch;
            let result = task.await;
            drop(_scratch);
            let _ = this.update(cx, |viewer, cx| {
                if viewer.shared().map(|doc| doc.entity_id()) != Some(owner) {
                    return;
                }
                if !matches!(
                    result,
                    Ok(Paged::Done { .. } | Paged::Equalized { changed: true, .. })
                ) && viewer.tab.blank_insert == Some((generation, after))
                {
                    viewer.tab.blank_insert = None;
                }
                match result {
                    Ok(Paged::Done { .. } | Paged::Equalized { changed: true, .. }) => {
                        viewer.editor.feedback_key("");
                        viewer.controls.page_op_notice = None;
                        viewer.record(json!({"event": "page-operation-done", "operation": name}));
                    }
                    Ok(Paged::Unchanged | Paged::Equalized { changed: false, .. }) => {
                        viewer.editor.feedback_key("");
                        viewer.record(
                            json!({"event": "page-operation-unchanged", "operation": name}),
                        );
                    }
                    Err(error) => viewer.page_op_failed(name, &error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A PDF from the picker goes in after the first `after` pages of the bytes of `generation`.
    pub(super) fn insert_pages_at(
        &mut self,
        after: u32,
        before: bool,
        generation: u64,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            return;
        }
        // PDFs, DjVu and images, made into one PDF first when they are not a single PDF (3b).
        let response = crate::shell::picker::Files::InsertPages { before }.pick(cx);
        self.controls.set_picker(true);
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let outcome = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                match outcome {
                    Ok(Ok(Some(sources)))
                        if !sources.is_empty()
                            && sources
                                .iter()
                                .all(|path| crate::pilot_edit::combine::combinable(path)) =>
                    {
                        let op = PageOp::Insert { after, sources };
                        viewer.run_page_op_for(op, generation, agent, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => viewer.page_op_failed("insert", &Error::new("dialog", ""), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Extract to New PDF: the targets, with the unsaved edits, into a file the picker names. The
    /// document is not changed.
    pub(super) fn extract_pages(
        &mut self,
        targets: Targets,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() {
            return;
        }
        let (Some(shared), Some(source)) = (self.shared().cloned(), self.output_source(cx)) else {
            self.page_op_failed("extract", &Error::new("busy", "errors.pageOps.prepare"), cx);
            return;
        };
        let Targets { pages, generation } = targets;
        let directory = source
            .destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned();
        let name = extract_name(&source.destination, &pages);
        let destination = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let choice = destination.await;
            let _ = this.update(cx, |viewer, cx| {
                // The reader approved the file as it is now, not as the worker finds it.
                let strings = &cx.global::<Settings>().active.strings;
                let choice = choice.map(|choice| {
                    choice.map(|path| path.map(|path| source.choose_copy(path, strings)))
                });
                viewer.controls.set_picker(false);
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                let copy = match choice {
                    Ok(Ok(Some(copy))) => copy,
                    Ok(Ok(None)) => {
                        viewer.record(json!({"event": "extract-cancelled"}));
                        return;
                    }
                    _ => {
                        viewer.page_op_failed("extract", &Error::new("dialog", ""), cx);
                        return;
                    }
                };
                #[cfg(test)]
                crate::store::drill::point("export:chosen").unwrap();
                let started = copy.and_then(|copy| {
                    shared.update(cx, |shared, cx| {
                        shared.extract(pages, generation, copy, source, cx)
                    })
                });
                let task = match started {
                    Ok(task) => task,
                    Err(error) => {
                        viewer.finish_extract_pages(Err(error), agent, cx);
                        return;
                    }
                };
                viewer.editor.feedback_key("pageOps.operationInProgress");
                cx.spawn(async move |this, cx| {
                    let written = task.await;
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.finish_extract_pages(written, agent, cx);
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn finish_extract_pages(
        &mut self,
        written: Result<std::path::PathBuf, Error>,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        match written {
            Ok(path) => {
                self.extracted_pages_saved(path, cx);
                if let Some(receipt) = agent {
                    receipt.written();
                }
            }
            Err(error) if error.code == "cancelled" => {
                self.editor.feedback_key("");
                self.record(json!({"event": "extract-cancelled"}));
            }
            Err(error) => self.page_op_failed("extract", &error, cx),
        }
    }
}

/// Visible physical dimensions (in points) for a blank page inserted beside `page`.
fn blank_page_size(page: Option<&PageBox>) -> (f64, f64) {
    let fallback = (
        f64::from(crate::whiteboard::A4_PORTRAIT_WIDTH),
        f64::from(crate::whiteboard::A4_PORTRAIT_HEIGHT),
    );
    let Some(page) = page else {
        return fallback;
    };
    let [x0, y0, x1, y1] = page.view_box;
    let unit = if page.user_unit.is_finite() && page.user_unit > 0.0 {
        page.user_unit
    } else {
        1.0
    };
    let raw_w = (x1 - x0).abs() * unit;
    let raw_h = (y1 - y0).abs() * unit;
    let (w, h) = if matches!(page.rotation % 360, 90 | 270) {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };
    if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
        (w, h)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn only_a_close_that_ends_the_app_asks_about_pages_being_extracted(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("extract-close", cx);
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let written = view.update(cx, |viewer, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
            let source = viewer.output_source(cx).expect("a source");
            let copy = source
                .choose_copy(dir.join("pages.pdf"), &Default::default())
                .unwrap();
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                let generation = shared.generation;
                shared
                    .extract(vec![0], generation, copy, source, cx)
                    .expect("the extraction starts")
            })
        });
        let last_window_ends = !cfg!(target_os = "macos");
        for (scope, asks) in [
            (Scope::Tab, false),
            (Scope::Window, last_window_ends),
            (Scope::Quit, true),
        ] {
            let decision = view.update_in(cx, |viewer, window, cx| {
                let answers = Confirmations::default();
                let decision = viewer.may_close(scope, false, &answers, window, cx);
                viewer.dismiss(window, cx);
                decision
            });
            let expected = if asks {
                Decision::Prompted
            } else {
                Decision::Ready
            };
            assert_eq!(decision, expected, "{scope:?}");
        }
        // Once it ended, however it did, nothing is left to ask about.
        cx.run_until_parked();
        drop(written);
        let decision = view.update_in(cx, |viewer, window, cx| {
            viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx)
        });
        assert_eq!(decision, Decision::Ready);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn platform() -> Modifiers {
        if cfg!(target_os = "macos") {
            Modifiers {
                platform: true,
                ..Default::default()
            }
        } else {
            Modifiers {
                control: true,
                ..Default::default()
            }
        }
    }

    #[test]
    fn the_page_list_selects_by_toggle_and_range() {
        let mut selection = Selection::default();
        selection.click(2, platform());
        selection.click(4, platform());
        assert_eq!(selection.pages, BTreeSet::from([2, 4]));
        selection.click(2, platform());
        assert_eq!(selection.pages, BTreeSet::from([4]));
        selection.click(
            7,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(selection.pages, (2..=7).collect());
        selection.click(5, Modifiers::default());
        assert!(selection.pages.is_empty());
    }

    #[test]
    fn shift_with_an_arrow_moves_the_end_of_the_range() {
        let mut selection = Selection::default();
        assert_eq!(
            selection.extend(1, false, 9),
            1,
            "the first page is the end"
        );
        assert_eq!(selection.pages, BTreeSet::from([1]));
        selection.clear();
        // A page visited since the last click is where a new range starts.
        selection.click(8, Modifiers::default());
        assert_eq!(selection.extend(3, true, 9), 4);
        assert_eq!(selection.pages, BTreeSet::from([3, 4]));
        selection.extend(4, false, 9);
        selection.extend(3, false, 9);
        assert_eq!(selection.pages, BTreeSet::from([2, 3]));
        // Shift+Click and the arrows share the range.
        selection.click(
            6,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        selection.extend(2, true, 9);
        assert_eq!(selection.pages, (3..=7).collect());
        // The range starts from the page clicked last, as with Shift+Click.
        selection.clear();
        selection.click(2, platform());
        selection.click(5, platform());
        selection.extend(1, true, 9);
        assert_eq!(selection.pages, BTreeSet::from([5, 6]));
        selection.select_all(9);
        assert_eq!(selection.extend(1, true, 9), 9);
        assert_eq!(selection.pages.len(), 9);
    }

    /// SB-T9: Select All, Invert, Toggle and Clear operate across `1..=count`.
    #[test]
    fn select_all_invert_toggle_and_clear_page_selection() {
        let mut selection = Selection::default();
        selection.toggle(2);
        selection.toggle(4);
        assert_eq!(selection.pages, BTreeSet::from([2, 4]));
        selection.invert(5);
        assert_eq!(selection.pages, BTreeSet::from([1, 3, 5]));
        selection.select_all(5);
        assert_eq!(selection.pages, BTreeSet::from([1, 2, 3, 4, 5]));
        selection.clear();
        assert!(selection.pages.is_empty());
    }

    /// T2: the selection names the same pages through a drag move, its Undo and Redo, an insertion
    /// before them, a deletion of one of them and a rotation; a Shift range starts from the same page.
    #[test]
    fn the_selection_follows_its_pages_through_every_change() {
        let mut selection = Selection::default();
        selection.click(2, platform());
        selection.click(3, platform());
        // Pages 2 and 3 of 5 dragged to the end.
        let moved = PageMap::move_pages(5, &[1, 2], 5).unwrap();
        selection.follow(&moved);
        assert_eq!(selection.pages, BTreeSet::from([4, 5]));
        selection.follow(&moved.invert());
        assert_eq!(selection.pages, BTreeSet::from([2, 3]), "Undo");
        selection.follow(&moved);
        assert_eq!(selection.pages, BTreeSet::from([4, 5]), "Redo");
        selection.follow(&PageMap::insert(5, 0, 2).unwrap());
        assert_eq!(selection.pages, BTreeSet::from([6, 7]));
        selection.follow(&PageMap::delete(7, &[5]).unwrap());
        assert_eq!(
            selection.pages,
            BTreeSet::from([6]),
            "page 6 is gone, page 7 is now 6"
        );
        selection.follow(&PageMap::touch(6, &[5]).unwrap());
        assert_eq!(selection.pages, BTreeSet::from([6]), "a rotated page stays");
        selection.click(
            4,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(
            selection.pages,
            BTreeSet::from([4, 5, 6]),
            "the anchor followed too"
        );
    }

    /// As for the other exports: a folder in the way when the chooser closes refuses the place,
    /// although it is gone before the worker starts.
    #[gpui::test]
    fn an_extract_destination_is_judged_when_the_chooser_closes(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("extract-late", cx);
        cx.executor().allow_parking();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("late.pdf");
        std::fs::create_dir(&path).unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("store")).unwrap());
            view.update(cx, |viewer, cx| {
                let targets = viewer.page_targets();
                viewer.extract_pages(targets, None, cx);
            })
        });
        let folder = path.clone();
        testing::on("export:chosen", move || std::fs::remove_dir(&folder));
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        testing::clear();
        cx.update(|_, cx| {
            let refused = cx
                .global::<Settings>()
                .active
                .strings
                .text("errors.export.writeFailed");
            let detail = view.read(cx).editor.feedback_detail().unwrap_or_default();
            assert!(detail.contains(refused), "{detail}");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_failed_page_operation_says_the_document_is_unchanged(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.page_op_failed("delete", &Error::new("io", "ENGINE_SENTINEL"), cx);
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|toast| toast.id.as_ref() == "viewer-editor-t")
                .unwrap();
            assert_eq!(
                toast.title.as_ref(),
                "Could not delete the pages. The document is unchanged."
            );
            assert!(toast.details.unwrap().contains("ENGINE_SENTINEL"));
        });
    }

    /// The store cannot say whether it took the new pages, so the reader hears that and what to do.
    #[gpui::test]
    fn a_page_operation_that_may_have_landed_does_not_say_unchanged(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let error = Error::new("store", "ENGINE_SENTINEL")
                .with_reason(crate::engine::UserReason::ChangeUncertain);
            viewer.page_op_failed("delete", &error, cx);
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|toast| toast.id.as_ref() == "viewer-editor-t")
                .unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert_eq!(
                toast.title.as_ref(),
                strings.text("errors.pageOps.uncertain")
            );
            assert!(
                !toast
                    .title
                    .contains(strings.text("errors.pageOps.unchanged"))
            );
            assert!(toast.title.contains(strings.text("pageOps.extractPages")));
        });
    }

    #[gpui::test]
    fn extracted_pages_success_shows_success_toast_not_error(cx: &mut gpui::TestAppContext) {
        use crate::ui::ToastTone;
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.editor.feedback_key("pageOps.operationInProgress");
            let saved = std::env::temp_dir().join("extracted-p2.pdf");
            viewer.finish_extract_pages(Ok(saved), None, cx);
            let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            assert!(
                !toasts.iter().any(|t| t.tone == ToastTone::Error),
                "successful page extraction must not emit an Error toast: {:?}",
                toasts
                    .iter()
                    .map(|t| (&t.id, t.tone, &t.title))
                    .collect::<Vec<_>>()
            );
            let success = toasts
                .iter()
                .find(|t| t.tone == ToastTone::Success)
                .expect("successful page extraction must emit a Success toast");
            assert!(
                success.title.contains("extracted-p2.pdf"),
                "success toast must include extracted filename: {}",
                success.title
            );
            assert!(
                success
                    .actions
                    .iter()
                    .any(|a| a.id.as_ref() == "export-reveal-in-folder"),
                "success toast must offer Show in folder"
            );
        });
    }

    #[gpui::test]
    fn insert_emits_djvu_text_loss_warning_only_on_committed_loss(cx: &mut gpui::TestAppContext) {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("insert-djvu-warn", cx);
        let emitted = Arc::new(AtomicUsize::new(0));
        let seen = emitted.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event, _| {
                if matches!(event, super::super::TabEvent::DjvuTextLost(_)) {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
        });

        // Single PDF or raster-only insert with no text loss stays silent.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.finish_page_op(
                    "insert",
                    None,
                    Ok(Paged::Done {
                        text_lost: Vec::new(),
                        change: crate::pilot_edit::Committed {
                            before: 0,
                            after: 1,
                        },
                    }),
                    cx,
                );
            });
        });
        assert_eq!(emitted.load(Ordering::SeqCst), 0);

        // Cancelled or failed insert never emits the warning.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.finish_page_op(
                    "insert",
                    None,
                    Err(Error::new("cancelled", "Cancelled")),
                    cx,
                );
                viewer.finish_page_op("insert", None, Err(Error::new("insert", "failed")), cx);
            });
        });
        assert_eq!(emitted.load(Ordering::SeqCst), 0);

        // Committed insert whose DjVu text was not preserved emits the warning once.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.finish_page_op(
                    "insert",
                    None,
                    Ok(Paged::Done {
                        text_lost: vec![crate::pilot_edit::combine::LostText {
                            file: "book.djvu".into(),
                            pages: vec![1],
                        }],
                        change: crate::pilot_edit::Committed {
                            before: 1,
                            after: 2,
                        },
                    }),
                    cx,
                );
            });
        });
        assert_eq!(emitted.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn opening_page_menu_actions_validate_captured_row_generation_and_global_reset(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            history::metadata::{Metadata, Opening},
            shell::{
                catalog::Command,
                commands::{Action, Origin},
            },
        };

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("opening-page-menu-row", cx);
        let extract_command = |entries: Vec<ui::MenuEntry<Choice>>, want: Action| {
            entries.into_iter().find_map(|entry| match entry {
                ui::MenuEntry::Item(item) => match item.value {
                    Choice::Command {
                        action,
                        target,
                        pages,
                    } if action == want => Some((!item.disabled, action, target, pages)),
                    _ => None,
                },
                _ => None,
            })
        };

        cx.update(|_, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared
                    .edits
                    .as_mut()
                    .expect("edits")
                    .import_metadata(Metadata {
                        opening: Some(Opening(None)),
                        ..Default::default()
                    });
                cx.notify();
            });
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 5];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                // Reader is on page 1 (default opening page).
                viewer.page = 1;
                cx.notify();
            });
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                assert_eq!(viewer.page, 1);
                assert_eq!(viewer.rail_opening_page(), None);

                // 1. With reader on page 1, Set Opening Page from page 3's thumbnail menu acts on page 3.
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(
                    Targets {
                        pages: vec![2],
                        generation,
                    },
                    focus,
                    cx,
                );
                let (enabled, action, target, pages) =
                    extract_command(entries, Action::SetOpeningPage)
                        .expect("page 3 menu must offer SetOpeningPage");
                assert!(enabled);
                viewer.dispatch_on(action, Origin::Menu, target, pages, window, cx);
                assert_eq!(
                    viewer.rail_opening_page(),
                    Some(3),
                    "SetOpeningPage from page 3 thumbnail must set page 3 even while viewing page 1"
                );

                // Undo reverts the opening-page change.
                let undo_target = Action::Reader(Command::Undo)
                    .state(viewer.focus_state(window, cx))
                    .target;
                viewer.dispatch_on(
                    Action::Reader(Command::Undo),
                    Origin::Menu,
                    undo_target,
                    None,
                    window,
                    cx,
                );
                assert_eq!(viewer.rail_opening_page(), None);

                // Re-set page 3 from thumbnail menu.
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(
                    Targets {
                        pages: vec![2],
                        generation,
                    },
                    focus,
                    cx,
                );
                let (_, action, target, pages) =
                    extract_command(entries, Action::SetOpeningPage).unwrap();
                viewer.dispatch_on(action, Origin::Menu, target, pages, window, cx);
                assert_eq!(viewer.rail_opening_page(), Some(3));

                // 2. Open page 3's menu (which offers Reset), then change opening page to page 5
                //    as a linked pane would. Selecting the stale Reset must leave page 5 intact.
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(
                    Targets {
                        pages: vec![2],
                        generation,
                    },
                    focus,
                    cx,
                );
                let (enabled, reset_action, reset_target, reset_pages) =
                    extract_command(entries, Action::ResetOpeningPage)
                        .expect("opening page menu must offer ResetOpeningPage");
                assert!(enabled);

                viewer.set_opening_page(Some(4), cx);
                assert_eq!(viewer.rail_opening_page(), Some(5));

                viewer.dispatch_on(
                    reset_action,
                    Origin::Menu,
                    reset_target,
                    reset_pages,
                    window,
                    cx,
                );
                assert_eq!(
                    viewer.rail_opening_page(),
                    Some(5),
                    "stale captured Reset from page 3 must not clear page 5"
                );

                // 3. Captured Reset on page 5 while page 5 is still the opening page clears it.
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(
                    Targets {
                        pages: vec![4],
                        generation,
                    },
                    focus,
                    cx,
                );
                let (_, action, target, pages) =
                    extract_command(entries, Action::ResetOpeningPage).unwrap();
                viewer.dispatch_on(action, Origin::Menu, target, pages, window, cx);
                assert_eq!(viewer.rail_opening_page(), None);

                // 4. Direct global Reset (pages = None) still clears any configured opening page.
                viewer.set_opening_page(Some(3), cx);
                assert_eq!(viewer.rail_opening_page(), Some(4));
                let global_reset_target = Action::ResetOpeningPage
                    .state(viewer.focus_state(window, cx))
                    .target;
                viewer.dispatch_on(
                    Action::ResetOpeningPage,
                    Origin::Menu,
                    global_reset_target,
                    None,
                    window,
                    cx,
                );
                assert_eq!(viewer.rail_opening_page(), None);

                // 5. Stale generation rejects both captured Set and captured Reset.
                viewer.set_opening_page(Some(2), cx);
                assert_eq!(viewer.rail_opening_page(), Some(3));
                let stale_set = Some(Targets {
                    pages: vec![3],
                    generation,
                });
                let stale_reset = Some(Targets {
                    pages: vec![2],
                    generation,
                });
                let doc_target = Action::ResetOpeningPage
                    .state(viewer.focus_state(window, cx))
                    .target;
                viewer.shared().unwrap().update(cx, |shared, _| {
                    shared.generation += 1;
                });
                viewer.dispatch_on(
                    Action::SetOpeningPage,
                    Origin::Menu,
                    doc_target,
                    stale_set,
                    window,
                    cx,
                );
                assert_eq!(
                    viewer.rail_opening_page(),
                    Some(3),
                    "stale generation must reject captured SetOpeningPage"
                );
                viewer.dispatch_on(
                    Action::ResetOpeningPage,
                    Origin::Menu,
                    doc_target,
                    stale_reset,
                    window,
                    cx,
                );
                assert_eq!(
                    viewer.rail_opening_page(),
                    Some(3),
                    "stale generation must reject captured ResetOpeningPage"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn page_op_summary_covers_delete_move_and_rotate_in_every_locale() {
        use crate::shell::catalog::{LANGUAGES, Strings};
        assert_eq!(
            PageOpSummary::from_op(&PageOp::Delete { pages: vec![0, 2] }),
            Some(PageOpSummary::Deleted(2))
        );
        assert_eq!(
            PageOpSummary::from_op(&PageOp::Move {
                pages: vec![1],
                insert_at: 0,
            }),
            Some(PageOpSummary::Moved(1))
        );
        assert_eq!(
            PageOpSummary::from_op(&PageOp::Rotate {
                pages: vec![0, 1, 2],
                angle: 90,
            }),
            Some(PageOpSummary::Rotated(3))
        );
        assert_eq!(
            PageOpSummary::from_op(&PageOp::RemoveCrop { pages: vec![0] }),
            None
        );
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for summary in [
                PageOpSummary::Deleted(1),
                PageOpSummary::Deleted(2),
                PageOpSummary::Deleted(5),
                PageOpSummary::Moved(1),
                PageOpSummary::Moved(2),
                PageOpSummary::Moved(5),
                PageOpSummary::Rotated(1),
                PageOpSummary::Rotated(2),
                PageOpSummary::Rotated(5),
            ] {
                let rendered = strings.count(summary.key(), summary.count());
                assert!(
                    !rendered.is_empty() && rendered != summary.key(),
                    "{code} {:?}: {rendered}",
                    summary
                );
                assert!(
                    !rendered.contains("{count}"),
                    "{code} {:?}: unresolved placeholder in {rendered}",
                    summary
                );
            }
        }
    }

    #[gpui::test]
    fn delete_move_drop_and_rotate_wire_undo_toast_and_guard_owner_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let (dir, view, cx) = editable_tab("page-op-real-wiring", cx);
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        let djvu_lost = Arc::new(AtomicUsize::new(0));
        let seen_lost = djvu_lost.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event, _| {
                if matches!(event, super::super::TabEvent::DjvuTextLost(_)) {
                    seen_lost.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![PAGE; 4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Drive real delete_pages, move_pages_by, drop_pages, rotate_pages, and crop_pages
        // through run_page_op_for -> SharedDocument::run_pages -> finish_page_op.
        let install_ok = |shared: &Entity<crate::workspace::document::SharedDocument>,
                          view: &Entity<Viewer>,
                          cx: &mut gpui::VisualTestContext| {
            let view_weak = view.downgrade();
            cx.update(|_, cx| {
                shared.update(cx, |shared, _| {
                    shared.intercept_page_op_for_test(move |op, doc, cx| {
                        let edits = doc.edits.as_mut().unwrap();
                        let before = edits.content();
                        let map = match op {
                            PageOp::Delete { pages } => PageMap::delete(4, pages).unwrap(),
                            PageOp::Move { pages, insert_at } => {
                                PageMap::move_pages(4, pages, *insert_at).unwrap()
                            }
                            PageOp::Rotate { pages, .. } | PageOp::Crop { pages, .. } => {
                                PageMap::touch(4, pages).unwrap()
                            }
                            _ => PageMap::identity(4),
                        };
                        edits.apply_pages_for_test(map, Vec::new());
                        let after = edits.content();
                        let updated = edits.clone();
                        let _ = view_weak.update(cx, |viewer, cx| {
                            if let Some(document) = viewer.document.as_mut() {
                                document.edits = Some(updated);
                            }
                            cx.notify();
                        });
                        gpui::Task::ready(Ok(Paged::Done {
                            text_lost: Vec::new(),
                            change: crate::pilot_edit::Committed { before, after },
                        }))
                    });
                });
            });
        };

        // 1. Real delete_pages -> "Deleted 2 pages" + Undo button.
        install_ok(&shared, &view, cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.delete_pages(
                    Targets {
                        pages: vec![0, 2],
                        generation,
                    },
                    None,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let toast = view
                .read(cx)
                .collect_toasts("tab-1", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                .expect("delete_pages must emit completion toast");
            assert_eq!(toast.title.as_ref(), "Deleted 2 pages");
            assert_eq!(toast.actions.len(), 1);
            assert_eq!(toast.actions[0].id.as_ref(), "page-op-undo");
        });

        // 2. Real move_pages_by -> "Moved 1 page" + Undo button.
        install_ok(&shared, &view, cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.move_pages_by(
                    true,
                    Targets {
                        pages: vec![0],
                        generation,
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let toast = view
                .read(cx)
                .collect_toasts("tab-1", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                .expect("move_pages_by must emit completion toast");
            assert_eq!(toast.title.as_ref(), "Moved 1 page");
            assert_eq!(toast.actions.len(), 1);
        });

        // 3. Real drop_pages -> "Moved 2 pages" + Undo button.
        install_ok(&shared, &view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.drop_pages(
                    Targets {
                        pages: vec![0, 1],
                        generation,
                    },
                    4,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let toast = view
                .read(cx)
                .collect_toasts("tab-1", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                .expect("drop_pages must emit completion toast");
            assert_eq!(toast.title.as_ref(), "Moved 2 pages");
            assert_eq!(toast.actions.len(), 1);
        });

        // 4. Real rotate_pages -> "Rotated 3 pages" + Undo button.
        install_ok(&shared, &view, cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.rotate_pages(
                    true,
                    Targets {
                        pages: vec![0, 1, 2],
                        generation,
                    },
                    None,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let toast = view
                .read(cx)
                .collect_toasts("tab-1", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                .expect("rotate_pages must emit completion toast");
            assert_eq!(toast.title.as_ref(), "Rotated 3 pages");
            assert_eq!(toast.actions.len(), 1);
        });

        // 5. Real crop_pages does not emit the delete/move/rotate Undo toast.
        install_ok(&shared, &view, cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.crop_pages(
                    vec![0],
                    Some(Margins {
                        top: 10.,
                        bottom: 10.,
                        left: 10.,
                        right: 10.,
                    }),
                    CropMirror::Uniform,
                    generation,
                    None,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                !view
                    .read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .iter()
                    .any(|t| t.id.as_ref() == "viewer-page-op-tab-1"),
                "crop_pages must not emit a delete/move/rotate Undo toast"
            );
        });

        // 6. Owner guard on Ok completion: switching documents while a delete finishes Ok must
        //    not emit a toast, clear the new view's feedback, or emit DjvuTextLost on the new view.
        let (tx, rx) = futures::channel::oneshot::channel::<Result<Paged, Error>>();
        cx.update(|_, cx| {
            shared.update(cx, |shared, _| {
                shared.intercept_page_op_for_test(move |_, _, cx| {
                    cx.spawn(async move |_, _| rx.await.unwrap())
                });
            });
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.delete_pages(
                    Targets {
                        pages: vec![0],
                        generation,
                    },
                    None,
                    cx,
                );
            });
        });

        // Switch the viewer to a different SharedDocument before the old task finishes.
        let other_path = dir.join("other-owner.pdf");
        std::fs::write(&other_path, b"%PDF-1.4\n%%EOF\n").unwrap();
        let other_rev = crate::engine::file_revision(&other_path).unwrap();
        cx.update(|_, cx| {
            let mut edits = crate::pilot_edit::PilotEdit::new(other_path.clone(), None);
            edits.import(Vec::new(), &other_rev).unwrap();
            let other = cx.new(|cx| {
                crate::workspace::document::SharedDocument::new(
                    other_path.clone(),
                    other_rev.clone(),
                    Some(edits),
                    cx,
                )
            });
            view.update(cx, |viewer, cx| {
                viewer.set_owner(other);
                viewer.editor.feedback_key("errors.pageOps.changed");
                cx.notify();
            });
        });
        tx.send(Ok(Paged::Done {
            text_lost: vec![crate::pilot_edit::combine::LostText {
                file: "old.djvu".into(),
                pages: vec![1],
            }],
            change: crate::pilot_edit::Committed {
                before: 0,
                after: 99,
            },
        }))
        .unwrap();
        cx.run_until_parked();

        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                viewer.controls.page_op_notice.is_none(),
                "stale owner completion must not set page_op_notice on the new document"
            );
            assert_eq!(
                djvu_lost.load(Ordering::SeqCst),
                0,
                "stale owner completion must not emit DjvuTextLost on the new document"
            );
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.pageOps.changed"),
                "stale owner completion must not clear the new document's feedback"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delete_move_and_rotate_emit_undo_toast_that_undoes_and_guards_stale_clicks(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};

        let (dir, view, cx) = editable_tab("page-op-undo-toast", cx);

        let cases = [
            ("delete", PageOpSummary::Deleted(1), "Deleted 1 page"),
            ("delete", PageOpSummary::Deleted(3), "Deleted 3 pages"),
            ("reorder", PageOpSummary::Moved(2), "Moved 2 pages"),
            ("rotate", PageOpSummary::Rotated(1), "Rotated 1 page"),
            ("rotate", PageOpSummary::Rotated(4), "Rotated 4 pages"),
        ];

        for (op_name, summary, expected_title) in cases {
            let after = cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    let (_, mut edits) = viewer.edit_snapshot().unwrap();
                    let before = edits.content();
                    edits
                        .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                        .unwrap();
                    let after = edits.content();
                    viewer.commit_edits(edits, cx);
                    viewer.finish_page_op(
                        op_name,
                        Some(summary),
                        Ok(Paged::Done {
                            text_lost: Vec::new(),
                            change: crate::pilot_edit::Committed { before, after },
                        }),
                        cx,
                    );
                    after
                })
            });
            cx.run_until_parked();

            let undo_click = cx.update(|_, cx| {
                let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
                let toast = toasts
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                    .expect("page operation completion toast expected");
                assert_eq!(toast.tone, ToastTone::Success);
                assert_eq!(toast.lifetime, ToastLifetime::SavedFile);
                assert_eq!(toast.title.as_ref(), expected_title);
                assert_eq!(toast.actions.len(), 1);
                assert_eq!(toast.actions[0].id.as_ref(), "page-op-undo");
                assert_eq!(toast.actions[0].label.as_ref(), "Undo");
                toast.actions[0].on_click.clone()
            });

            // Clicking the toast's Undo button undoes the change and clears the toast.
            cx.update(|window, cx| undo_click(window, cx));
            cx.run_until_parked();

            cx.read(|cx| {
                let viewer = view.read(cx);
                let (_, edits) = viewer.edit_snapshot().unwrap();
                assert_ne!(
                    edits.content(),
                    after,
                    "{op_name}: Undo must change content"
                );
                assert_eq!(edits.live().count(), 0, "{op_name}: Undo must revert edit");
                assert!(
                    !viewer
                        .collect_toasts("tab-1", &view, cx)
                        .iter()
                        .any(|t| t.id.as_ref() == "viewer-page-op-tab-1"),
                    "{op_name}: toast must clear after Undo"
                );
            });
        }

        // The toast must never promise an Undo button while saving, composing a note, editing in
        // Text Review, placing a picture, running a busy job, or showing a modal dialog.
        let captured_undo = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let before = edits.content();
                edits
                    .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                    .unwrap();
                let after = edits.content();
                viewer.commit_edits(edits, cx);
                viewer.finish_page_op(
                    "delete",
                    Some(PageOpSummary::Deleted(1)),
                    Ok(Paged::Done {
                        text_lost: Vec::new(),
                        change: crate::pilot_edit::Committed { before, after },
                    }),
                    cx,
                );
                viewer
                    .collect_toasts("tab-1", &cx.entity(), cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                    .unwrap()
                    .actions[0]
                    .on_click
                    .clone()
            })
        });
        let assert_no_undo_button = |reason: &str, cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let toast = view
                    .read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                    .unwrap_or_else(|| panic!("{reason}: completion toast should still render"));
                assert_eq!(toast.title.as_ref(), "Deleted 1 page");
                assert!(
                    toast.actions.is_empty(),
                    "{reason}: toast must not promise Undo when Undo cannot run"
                );
            });
        };

        // Saving blocks Undo.
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        cx.update(|_, cx| shared.update(cx, |s, _| s.saving = true));
        assert_no_undo_button("during Save", cx);
        cx.update(|window, cx| captured_undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 1));
        cx.update(|_, cx| shared.update(cx, |s, _| s.saving = false));

        // Open sticky note blocks Undo.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let note = crate::pilot_edit::NoteDraft::sticky(0, PAGE, [60., 160.], "#ffc400")
                    .unwrap();
                viewer.restore_note_for_test(note, cx);
            });
        });
        assert_no_undo_button("with open sticky note", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.cancel_note(window, cx));
        });

        // Open Text Review blocks Undo.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::ToggleTextReview),
                    Origin::Toolbar,
                    target,
                    window,
                    cx,
                );
            });
        });
        assert_no_undo_button("with Text Review open", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::ToggleTextReview),
                    Origin::Toolbar,
                    target,
                    window,
                    cx,
                );
            });
        });

        // Busy editor blocks Undo.
        cx.update(|_, cx| view.update(cx, |v, _| v.editor.set_busy_for_test(true)));
        assert_no_undo_button("while editor is busy", cx);
        cx.update(|_, cx| view.update(cx, |v, _| v.editor.set_busy_for_test(false)));

        // Open modal dialog blocks Undo.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::ClearRecent, Origin::Menu, target, window, cx);
            });
        });
        assert_no_undo_button("while modal dialog is open", cx);
        cx.update(|window, cx| view.update(cx, |v, cx| v.dismiss(window, cx)));

        // Once unblocked, Undo returns and clicking it reverts the edit.
        let restored_undo = cx.read(|cx| {
            let toast = view
                .read(cx)
                .collect_toasts("tab-1", &view, cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                .unwrap();
            assert_eq!(toast.actions.len(), 1);
            toast.actions[0].on_click.clone()
        });
        cx.update(|window, cx| restored_undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 0));

        // Unchanged and failed operations do not emit the completion toast.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.finish_page_op(
                    "delete",
                    Some(PageOpSummary::Deleted(1)),
                    Ok(Paged::Unchanged),
                    cx,
                );
                assert!(
                    !viewer
                        .collect_toasts("tab-1", &cx.entity(), cx)
                        .iter()
                        .any(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                );
                viewer.finish_page_op(
                    "delete",
                    Some(PageOpSummary::Deleted(1)),
                    Err(Error::new("delete", "failed")),
                    cx,
                );
                assert!(
                    !viewer
                        .collect_toasts("tab-1", &cx.entity(), cx)
                        .iter()
                        .any(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                );
            });
        });

        // A later edit hides the stale toast and prevents a captured Undo click from undoing it.
        let stale_undo = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let before = edits.content();
                edits
                    .highlight(0, PAGE, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                    .unwrap();
                let after = edits.content();
                viewer.commit_edits(edits, cx);
                viewer.finish_page_op(
                    "rotate",
                    Some(PageOpSummary::Rotated(2)),
                    Ok(Paged::Done {
                        text_lost: Vec::new(),
                        change: crate::pilot_edit::Committed { before, after },
                    }),
                    cx,
                );
                viewer
                    .collect_toasts("tab-1", &cx.entity(), cx)
                    .into_iter()
                    .find(|t| t.id.as_ref() == "viewer-page-op-tab-1")
                    .unwrap()
                    .actions[0]
                    .on_click
                    .clone()
            })
        });
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .highlight(0, PAGE, &[[20., 140., 100., 140., 20., 126., 100., 126.]])
                    .unwrap();
                viewer.commit_edits(edits, cx);
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer
                    .collect_toasts("tab-1", &view, cx)
                    .iter()
                    .any(|t| t.id.as_ref() == "viewer-page-op-tab-1"),
                "a newer edit must immediately hide the stale Undo toast"
            );
        });
        cx.update(|window, cx| stale_undo(window, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            assert_eq!(
                edits.live().count(),
                2,
                "stale Undo click must not undo a later edit"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn blank_page_size_matches_visible_dimensions_including_rotation_and_user_unit() {
        let letter = PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        assert_eq!(blank_page_size(Some(&letter)), (612., 792.));

        let rotated = PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 90,
            user_unit: 2.,
        };
        assert_eq!(blank_page_size(Some(&rotated)), (1584., 1224.));

        assert_eq!(blank_page_size(None), (595., 842.));
    }

    #[gpui::test]
    fn ordinary_pdf_can_insert_blank_page_from_menu_and_thumbnail_targets(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{linked, logged};

        let (linked, cx) = linked(cx, "ordinary-blank-page");
        let (a, log, dir) = cx.read(|cx| {
            let linked = linked.read(cx);
            (linked.a.clone(), linked.log.clone(), linked.dir.clone())
        });

        // Page thumbnail context menu offers Insert Blank Page on an ordinary PDF.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                assert!(!viewer.is_whiteboard(cx));
                let targets = viewer.page_targets_at(2);
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(targets, focus, cx);
                let has_blank = entries.iter().any(|entry| {
                    matches!(
                        entry,
                        ui::MenuEntry::Item(item)
                            if matches!(
                                item.value,
                                Choice::Command {
                                    action: Action::InsertBlankPage,
                                    ..
                                }
                            ) && !item.disabled
                    )
                });
                assert!(
                    has_blank,
                    "thumbnail context menu must offer InsertBlankPage"
                );
            });
        });

        // Dispatching InsertBlankPage without targets inserts after the current page, and an
        // immediate second press while paging is active is ignored.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.page = 2;
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::InsertBlankPage, Origin::Menu, target, window, cx);
                viewer.dispatch(Action::InsertBlankPage, Origin::Menu, target, window, cx);
            });
        });
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["operation"], "insert");
        assert_eq!(ops[0]["after"], 2);
        assert_eq!(ops[0]["blank"], true);
        assert!(ops[0].get("whiteboard").is_none());

        // Dispatching InsertBlankPage with explicit thumbnail targets inserts after the last target.
        // Swap to a fresh SharedDocument so the second dispatch does not race the first task.
        let path = dir.join("pages.pdf");
        let revision = crate::engine::file_revision(&path).unwrap();
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
                edits.import(Vec::new(), &revision).unwrap();
                let fresh = cx.new(|cx| {
                    crate::workspace::document::SharedDocument::new(
                        path.clone(),
                        revision.clone(),
                        Some(edits),
                        cx,
                    )
                });
                viewer.set_owner(fresh);
                let targets = viewer.page_targets_at(3);
                let doc_target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch_on(
                    Action::InsertBlankPage,
                    Origin::Menu,
                    doc_target,
                    Some(targets),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[1]["operation"], "insert");
        assert_eq!(ops[1]["after"], 3);
        assert_eq!(ops[1]["blank"], true);

        // Top-menu InsertBlankPage (pages = None) honors multi-page thumbnail selection.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
                edits.import(Vec::new(), &revision).unwrap();
                let fresh = cx.new(|cx| {
                    crate::workspace::document::SharedDocument::new(
                        path.clone(),
                        revision.clone(),
                        Some(edits),
                        cx,
                    )
                });
                viewer.set_owner(fresh);
                viewer.page = 1;
                viewer.rail.selection.toggle(1);
                viewer.rail.selection.toggle(3);
                let doc_target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::InsertBlankPage, Origin::Menu, doc_target, window, cx);
            });
        });
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[2]["operation"], "insert");
        assert_eq!(ops[2]["after"], 3);
        assert_eq!(ops[2]["blank"], true);

        // Whiteboards expose AddWhiteboardPage without a duplicate InsertBlankPage command in
        // either the thumbnail context menu or More Tools.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                let targets = viewer.page_targets_at(1);
                let board_focus = Focus {
                    whiteboard: true,
                    ..viewer.focus_state(window, cx)
                };
                let entries = viewer.page_menu_entries(targets, board_focus, cx);
                let menu_actions: Vec<Action> = entries
                    .into_iter()
                    .filter_map(|entry| match entry {
                        ui::MenuEntry::Item(item) => match item.value {
                            Choice::Command { action, .. } => Some(action),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect();
                assert!(
                    menu_actions.contains(&Action::AddWhiteboardPage),
                    "whiteboard thumbnail menu must offer AddWhiteboardPage"
                );
                assert!(
                    !menu_actions.contains(&Action::InsertBlankPage),
                    "whiteboard thumbnail menu must not duplicate InsertBlankPage"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}
