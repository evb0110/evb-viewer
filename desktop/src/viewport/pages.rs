//! Page operations from a view (M18, section 9.2): the page list's selection, the commands that act on
//! it (Electron's page context menu and selection bar), and the reading position each view keeps through
//! an operation's page-identity delta. The operation itself belongs to the shared document.
use super::{Source, Viewer, agent::PageReceipt, controls::Choice};
use crate::ui::ControlStates as _;
use crate::{
    engine::Error,
    history::pages::PageMap,
    jobs::{Stop, files},
    layout::{self, PageBox},
    output::pdf_copy::Written,
    pilot_edit::{
        Margins, PageOp, PageProgress, Paged,
        combine_progress::{self, Progress, Ran},
        extract_name,
    },
    shell::{
        catalog::Command,
        commands::{Action, Focus, Origin},
        menu_icons,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui,
};
use futures::StreamExt as _;
use gpui::{
    AnyElement, Bounds, Context, Modifiers, MouseButton, Pixels, Role, Window, div, point,
    prelude::*, px, size, svg,
};
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc, time::SystemTime};

pub(super) enum RailKey {
    Move(isize),
    Extend(bool),
    Toggle,
    First,
    Last,
}

pub(super) fn rail_key(key: &str, m: Modifiers) -> Option<RailKey> {
    use RailKey::*;
    match key {
        "up" | "left" | "down" | "right" if m.shift && !(m.control || m.platform || m.alt) => {
            Some(Extend(matches!(key, "down" | "right")))
        }
        _ if m.modified() => None,
        "down" | "right" => Some(Move(1)),
        "up" | "left" => Some(Move(-1)),
        "pagedown" => Some(Move(5)),
        "pageup" => Some(Move(-5)),
        "home" => Some(First),
        "end" => Some(Last),
        "space" => Some(Toggle),
        _ => None,
    }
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

    /// Plain navigation moves the origin of the next Shift range without unticking pages.
    pub fn move_cursor(&mut self, page: usize) {
        self.anchor = Some(page);
        self.end = Some(page);
    }

    /// Toggles one-based `page` via its checkbox without clearing other selected pages.
    pub fn toggle(&mut self, page: usize) {
        if !self.pages.remove(&page) {
            self.pages.insert(page);
        }
        self.move_cursor(page);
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

/// The insertion that runs from this view.
pub(super) struct Inserting {
    stop: Stop,
    at: Progress,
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

    /// The one owner of which pages `action` acts on from `source` (`pages`: captured by a page menu).
    pub(super) fn command_targets(
        &self,
        action: Action,
        source: Origin,
        pages: Option<Targets>,
    ) -> Targets {
        use Action::*;
        if let Some(pages) = pages {
            return pages;
        }
        let count = self.pages().len();
        let one = |page: usize| Targets {
            pages: (count > 0)
                .then(|| page.clamp(1, count) as u32 - 1)
                .into_iter()
                .collect(),
            generation: self.shown_generation(),
        };
        match action {
            Reader(Command::Print | Command::ExportDocx | Command::Crop)
            | ExportPdf
            | SplitPages
            | CombinePages
            | ExportImages
            | ExportTiff
            | ConvertDjvu
            | DeletePages => self.selected_page_targets(),
            Reader(Command::PrintCurrentPage) | SetOpeningPage => one(self.page),
            InsertPagesAfter if source == Origin::Platform => one(count),
            RotatePagesClockwise | RotatePagesCounterclockwise | ExtractPages => {
                if source == Origin::Agent {
                    self.selected_page_targets()
                } else {
                    self.page_targets()
                }
            }
            EqualizePageSizes | InsertBlankPage | InsertPagesBefore | InsertPagesAfter
            | MovePagesUp | MovePagesDown => self.page_targets(),
            _ => Targets {
                pages: Vec::new(),
                generation: 0,
            },
        }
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
        mut focus: Focus,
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
        focus.target_pages = targets.pages.len();
        let row = |action: Action, focus: Focus| -> ui::MenuEntry<Choice> {
            let state = action.state(focus);
            let mut item = ui::MenuItem::new(
                Choice::Command {
                    action,
                    target: state.target,
                    origin: Origin::Menu,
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
                    origin: Origin::Menu,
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
            row(Reader(Command::Crop), focus),
            row(SplitPages, focus),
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
        if self.editor.busy() || agent.as_ref().is_some_and(|r| r.stale(self, cx)) {
            return;
        }
        // Callers finish an open note first. One opened since then still names its page by number.
        if self.editor.label_draft().is_some() || self.has_unsaved_note(cx) {
            let error = Error::new("busy", "pageOps.operationInProgress");
            self.page_op_failed(op.name(), &error, cx);
            return;
        }
        let (Some(shared), Some(pages)) = (self.shared().cloned(), self.pdf_pages()) else {
            return;
        };
        let name = op.name();
        let summary = match &op {
            PageOp::Delete { pages } => Some(("pageOps.deletedDone", pages.len())),
            PageOp::Move { pages, .. } => Some(("pageOps.movedDone", pages.len())),
            PageOp::Rotate { pages, .. } => Some(("pageOps.rotatedDone", pages.len())),
            PageOp::Split { pages, .. } => Some(("pageOps.splitDone", pages.len())),
            _ => None,
        };
        let blank = match &op {
            PageOp::Blank { after, .. } => Some((generation, *after)),
            _ => None,
        };
        let mut event = json!({"event": "page-operation", "operation": name,
            "pages": op.pages().iter().map(|page| page + 1).collect::<Vec<_>>()});
        if let PageOp::Insert { after, sources } = &op {
            event["after"] = json!(after);
            event["files"] = json!(sources.len());
        }
        if let PageOp::Blank { after, whiteboard } = &op {
            event["after"] = json!(after);
            event["whiteboard"] = json!(whiteboard);
        }
        self.record(event);
        let started = match &op {
            PageOp::Insert { sources, .. } => {
                let files = sources.len();
                self.start_insert(&shared, (op, files), pages, generation, agent.is_some(), cx)
                    .map(|(task, stop)| (task, Some(stop)))
            }
            _ => shared
                .update(cx, |shared, cx| {
                    shared.run_pages(op, pages, generation, agent.is_some(), cx)
                })
                .map(|task| (task, None)),
        };
        let (task, inserting) = match started {
            Ok(task) => task,
            Err(error) => {
                self.page_op_failed(name, &error, cx);
                return;
            }
        };
        self.tab.blank_insert = blank;
        // An insertion says more in its own notice.
        self.editor.feedback_key(match inserting {
            Some(_) => "",
            None => "pageOps.operationInProgress",
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // The document took it or not, whatever became of this view.
            if let Some(receipt) = agent
                && let Ok(Paged::Done { change, .. }) = &result
            {
                receipt.committed(*change);
            }
            let _ = this.update(cx, |viewer, cx| {
                // The document was free before this view heard of it, so the next insertion may run already.
                if let Some(ended) = &inserting {
                    viewer.inserting.take_if(|now| now.stop.same(ended));
                }
                if viewer.shared() != Some(&shared) {
                    return;
                }
                if let Ok(Paged::Done { change, .. }) = &result {
                    if let Some((key, count)) = summary
                        && shared
                            .read(cx)
                            .edits
                            .as_ref()
                            .is_some_and(|edits| edits.content() == change.after)
                    {
                        viewer.record_undo_notice(change.after, key, true, Some(count));
                    }
                } else if viewer.tab.blank_insert == blank {
                    viewer.tab.blank_insert = None;
                }
                viewer.finish_page_op(name, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn finish_page_op(
        &mut self,
        name: &'static str,
        result: Result<Paged, Error>,
        cx: &mut Context<Self>,
    ) {
        match result {
            // The selection follows its pages when this view reads the new bytes.
            Ok(Paged::Done { losses, .. }) => {
                self.editor.feedback_key("");
                if !losses.is_empty() {
                    cx.emit(super::TabEvent::InsertLost(losses));
                }
                self.record(json!({"event": "page-operation-done", "operation": name}));
            }
            Ok(Paged::Equalized { changed: true, .. }) => {
                self.editor.feedback_key("");
                self.record(json!({"event": "page-operation-done", "operation": name}));
            }
            Ok(Paged::Unchanged | Paged::Equalized { changed: false, .. }) => {
                self.editor.feedback_key("");
                self.record(json!({"event": "page-operation-unchanged", "operation": name}));
            }
            Err(error) if error.code == "cancelled" => {
                self.editor.feedback_key("pageOps.canceled");
                self.record(json!({"event": "page-operation-cancelled", "operation": name}));
            }
            Err(error) => self.page_op_failed(name, &error, cx),
        }
    }

    /// Starts an insertion of `files` files that the reader can follow and stop.
    fn start_insert(
        &mut self,
        shared: &gpui::Entity<crate::workspace::document::SharedDocument>,
        (op, files): (PageOp, usize),
        pages: Arc<[PageBox]>,
        generation: u64,
        by_agent: bool,
        cx: &mut Context<Self>,
    ) -> Result<(gpui::Task<Result<Paged, Error>>, Stop), Error> {
        let stop = Stop::default();
        let (reporter, mut reports) =
            combine_progress::reports::<()>(cx.background_executor().clone());
        let told = move |at| {
            if let PageProgress::Files(at) = at {
                reporter.progress(at);
            }
        };
        let task = shared.update(cx, |shared, cx| {
            shared.run_pages_cancellable(op, pages, generation, by_agent, (stop.clone(), told), cx)
        })?;
        self.inserting = Some(Inserting {
            stop: stop.clone(),
            at: Progress::new(files),
        });
        let started = stop.clone();
        cx.spawn(async move |this, cx| {
            while let Some(Ran::Progress(at)) = reports.next().await {
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(inserting) = viewer.inserting.as_mut()
                        && inserting.stop.same(&stop)
                    {
                        inserting.at = at;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        Ok((task, started))
    }

    /// Where the insertion that runs here is, with Cancel.
    pub(super) fn insert_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &gpui::App,
    ) -> Option<ui::ToastItem> {
        let Inserting { stop, at } = self.inserting.as_ref()?;
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings.text("pageOps.operationInProgress").to_owned();
        let mut item = ui::ToastItem::new(format!("insert-{tab_id}"), ui::ToastTone::Info, title)
            .lifetime(ui::ToastLifetime::Persistent)
            .dismissible(false);
        item.spinning = true;
        if stop.stopped() {
            return Some(item.description(strings.text("pageOps.canceling").to_owned()));
        }
        item.progress_percent = at.fraction().map(|fraction| (fraction * 100.) as u8);
        item.phase = Some((at.phase(), at.line(strings).into()));
        if at.is_finishing() {
            return Some(item);
        }
        let (stop, viewer) = (stop.clone(), viewer.downgrade());
        let cancel = strings.text("common.cancel").to_owned();
        Some(item.action(ui::ToastAction::new(
            "insert-cancel",
            cancel,
            move |_, cx| {
                stop.stop();
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.record(json!({"event": "insert-cancel-requested"}));
                    cx.notify();
                });
            },
        )))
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
            _ if error.message.contains("Cannot omit form answers") => {
                self.editor.feedback_key("pageOps.omittedAnswers")
            }
            _ if error.message.contains("Cannot omit shared PDF data") => {
                self.editor.feedback_key("pageOps.extractShared")
            }
            _ if error.message.contains("Cannot delete all pages") => self
                .editor
                .feedback_key_with_detail("errors.pageOps.deleteAll", detail),
            _ if error.user_reason == Some(crate::engine::UserReason::OutputNameTaken) => {
                self.editor.feedback_key("errors.export.nameTaken")
            }
            _ if error.user_reason == Some(crate::engine::UserReason::ChangeUncertain) => self
                .editor
                .feedback_error("errors.pageOps.uncertain", error),
            _ if error.user_reason == Some(crate::engine::UserReason::PublicationUncertain) => self
                .editor
                .feedback_error("errors.save.publicationUncertain", error),
            // Every other refusal comes before the store took the new pages.
            _ => self.editor.feedback_unchanged(
                crate::shell::catalog::file_error_key(error).unwrap_or(match name {
                    "rotate" => "errors.pageOps.rotate",
                    "delete" => "errors.pageOps.delete",
                    "reorder" => "errors.pageOps.reorder",
                    "insert" => "errors.pageOps.insertFile",
                    "crop" => "errors.pageOps.crop",
                    "removeCrop" => "errors.pageOps.removeCrop",
                    "equalizeSizes" => "errors.pageOps.equalizeSizes",
                    "split" => "errors.pageOps.split",
                    _ => "errors.pageOps.extract",
                }),
                (error.code == "destination").then(|| error.message.clone()),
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
        generation: u64,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        let op = match margins {
            Some(margins) => PageOp::Crop {
                pages,
                margins,
                mirror_from: None,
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

    /// Inserts dropped files after the first `after` pages of the bytes of `generation`, in their
    /// order (ED-31, SB-T9). Names the files that cannot go in, or says why none can now.
    pub(super) fn insert_files_at(
        &mut self,
        after: u32,
        files: Vec<std::path::PathBuf>,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.insert_refusal(cx) {
            let text = cx.global::<Settings>().active.strings.text(key).to_owned();
            self.record(json!({"event": "page-drop-refused", "reason": key}));
            cx.emit(super::TabEvent::DropNotice(text));
            return;
        }
        let id = self.document.as_ref().map(|doc| doc.id);
        let place = files.first().cloned().unwrap_or_default();
        let work = files::run(place, cx.background_executor(), move || {
            files
                .into_iter()
                .partition::<Vec<_>, _>(|path| crate::pilot_edit::combine::combinable(path))
        });
        cx.spawn_in(window, async move |this, cx| {
            let (sources, left_out) = work.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                if !left_out.is_empty() {
                    let text = not_inserted(&left_out, &cx.global::<Settings>().active.strings);
                    viewer.record(json!({"event": "page-drop-left-out", "files": left_out.len()}));
                    cx.emit(super::TabEvent::DropNotice(text));
                }
                if !sources.is_empty() {
                    if let Some(key) = viewer.insert_refusal(cx) {
                        let text = cx.global::<Settings>().active.strings.text(key).to_owned();
                        cx.emit(super::TabEvent::DropNotice(text));
                        return;
                    }
                    viewer.after_note(window, cx, move |viewer, _, cx| {
                        viewer.run_page_op(PageOp::Insert { after, sources }, generation, cx);
                    });
                }
            });
        })
        .detach();
    }

    /// Why no pages can go into this document now, as a catalog key.
    fn insert_refusal(&self, cx: &gpui::App) -> Option<&'static str> {
        let (Some(shared), Some(_)) = (self.shared(), self.pdf_pages()) else {
            return Some("errors.annotation.documentNotEditable");
        };
        if !self.accepts_input() {
            return Some("errors.annotation.historyBusy");
        }
        match shared.read(cx).pages_blocked() {
            Some("errors.pageOps.prepare") => Some("errors.pageOps.prepare"),
            Some(_) => Some("errors.annotation.historyBusy"),
            None => None,
        }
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
            .text_size(ui::font_px(cx, ui::tokens::FONT_SIZE_SM))
            .text_color(theme.muted)
            .bg(theme.canvas)
            .when(enabled, |el| {
                el.keyboard_control(theme).control_states(theme.bar, false)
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
        // The strip can receive a second press before the view sees the shared edit lock.
        if !self.is_whiteboard(cx)
            || !self.editable()
            || self.shared().is_some_and(|owner| owner.read(cx).paging())
        {
            return;
        }
        self.run_page_op(
            PageOp::Blank {
                after: self.pages().len() as u32,
                whiteboard: true,
            },
            self.shown_generation(),
            cx,
        );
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
        if self.editor.busy() || agent.as_ref().is_some_and(|r| r.stale(self, cx)) {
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
                    Ok(Ok(Some(sources))) if !sources.is_empty() => {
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
    pub(super) fn extract_pages_with_options(
        &mut self,
        targets: Targets,
        options: crate::output::ExtractOptions,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() || agent.as_ref().is_some_and(|r| r.stale(self, cx)) {
            return;
        }
        let (Some(shared), Some(source)) = (self.shared().cloned(), self.output_source(cx)) else {
            self.page_op_failed("extract", &Error::new("busy", "errors.pageOps.prepare"), cx);
            return;
        };
        if !self.targets_current(targets.generation, cx) {
            return;
        }
        let Targets { pages, generation } = targets;
        let directory = crate::output::folder(&source.destination);
        let name = extract_name(&source.destination, &pages);
        let destination = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        let id = self.document.as_ref().map(|doc| doc.id);
        let strings = cx.global::<Settings>().active.strings.clone();
        cx.spawn(async move |this, cx| {
            let choice = destination.await;
            let closed = SystemTime::now();
            let (choice, source) = match choice {
                Ok(Ok(Some(path))) => {
                    // The drive can take its time to tell what is there.
                    let chosen = files::run(path.clone(), cx.background_executor(), move || {
                        (source.choose_copy(closed, path, &strings), source)
                    });
                    let (copy, source) = chosen.await;
                    (Ok(Some(copy)), source)
                }
                Ok(Ok(None)) => (Ok(None), source),
                _ => (Err(()), source),
            };
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                if viewer.document.as_ref().map(|doc| doc.id) != id
                    || agent.as_ref().is_some_and(|r| r.stale(viewer, cx))
                {
                    return;
                }
                let copy = match choice {
                    Ok(Some(copy)) => copy,
                    Ok(None) => {
                        viewer.record(json!({"event": "extract-cancelled"}));
                        return;
                    }
                    Err(()) => {
                        viewer.page_op_failed("extract", &Error::new("dialog", ""), cx);
                        return;
                    }
                };
                #[cfg(test)]
                crate::store::drill::point("export:chosen").unwrap();
                let started = copy.and_then(|copy| {
                    shared.update(cx, |shared, cx| {
                        shared.extract(pages, generation, options, copy, source, cx)
                    })
                });
                let task = match started {
                    Ok(task) => task,
                    Err(error) => {
                        viewer.finish_extract_pages(Err(error), cx);
                        return;
                    }
                };
                viewer.editor.feedback_key("pageOps.operationInProgress");
                viewer.follow_extraction(task, agent, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Waits for the worker, which goes on without this view.
    pub(super) fn follow_extraction(
        &self,
        task: gpui::Task<Result<Written, Error>>,
        agent: Option<PageReceipt>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let written = task.await;
            // The reader may have closed this tab. The agent hears what became of the file all the same.
            if let Some(receipt) = agent {
                receipt.extracted(&written);
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_extract_pages(written, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn finish_extract_pages(
        &mut self,
        written: Result<Written, Error>,
        cx: &mut Context<Self>,
    ) {
        match written {
            Ok(written) => {
                self.extracted_pages_saved(written.path.clone(), written.signature_warning, cx);
                cx.emit(super::TabEvent::PagesExtracted(written));
            }
            Err(error) if error.code == "cancelled" => {
                self.editor.feedback_key("");
                self.record(json!({"event": "extract-cancelled"}));
            }
            Err(error) => self.page_op_failed("extract", &error, cx),
        }
    }
}

/// Names the first dropped files that cannot be inserted.
fn not_inserted(files: &[std::path::PathBuf], strings: &crate::shell::catalog::Strings) -> String {
    const NAMED: usize = 5;
    let mut names: Vec<String> = files
        .iter()
        .take(NAMED)
        .map(|path| {
            let name = path.file_name().unwrap_or(path.as_os_str());
            format!("\u{2068}{}\u{2069}", name.to_string_lossy())
        })
        .collect();
    if files.len() > NAMED {
        names.push("…".into());
    }
    strings
        .text("pageOps.notInserted")
        .replace("{names}", &names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drops `names` on the page list with a real file drag. Returns what the window would open as
    /// tabs, and the notices.
    fn drop_on_list(
        dir: &std::path::Path,
        view: &gpui::Entity<Viewer>,
        names: &[&str],
        cx: &mut gpui::VisualTestContext,
    ) -> (Vec<std::path::PathBuf>, Vec<String>) {
        use std::{cell::RefCell, rc::Rc};
        let notices = Rc::new(RefCell::new(Vec::new()));
        let seen = notices.clone();
        let watch = cx.update(|_, cx| {
            cx.subscribe(view, move |_, event, _| {
                if let super::super::TabEvent::DropNotice(text) = event {
                    seen.borrow_mut().push(text.clone());
                }
            })
        });
        let position = view.read_with(cx, |viewer, _| {
            let [x, y, width, height] =
                viewer.rail.logged_bounds().expect("the page list is shown");
            point(px(x + width / 2.), px(y + height / 2.))
        });
        let mut paths = gpui::ExternalPaths(Default::default());
        paths.0.extend(names.iter().map(|name| dir.join(name)));
        cx.simulate_event(gpui::FileDropEvent::Entered { position, paths });
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
        cx.run_until_parked();
        drop(watch);
        let opened = cx.update(|_, cx| crate::application::queued_for_test(cx));
        let notices = notices.borrow().clone();
        (opened, notices)
    }

    fn list_shown<'a>(
        name: &str,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        view.update_in(cx, |viewer, window, cx| {
            viewer.log = crate::workspace::session::Trace::open(&dir.join("viewer.jsonl"));
            viewer.toggle_sidebar(window, cx);
        });
        for _ in 0..3 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
        (dir, view, cx)
    }

    /// The number of files of each insertion that began.
    fn inserted(dir: &std::path::Path) -> Vec<serde_json::Value> {
        let log = dir.join("viewer.jsonl");
        crate::viewport::tab::tests::logged(&log, "editing", "page-operation")
            .into_iter()
            .map(|line| line["files"].clone())
            .collect()
    }

    #[gpui::test]
    fn a_mixed_drop_on_the_page_list_inserts_the_pages_and_names_the_rest(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = list_shown("list-drop-mixed", cx);
        std::fs::write(dir.join("attachment"), b"%PDF-1.7").unwrap();
        let names = ["b.pdf", "notes.docx", "a.PNG", "table.xlsx", "attachment"];
        let (opened, notices) = drop_on_list(&dir, &view, &names, cx);
        assert!(opened.is_empty(), "opened as tabs instead: {opened:?}");
        assert_eq!(
            notices,
            [
                "Not inserted, unsupported file type: \u{2068}notes.docx\u{2069}, \u{2068}table.xlsx\u{2069}"
            ]
        );
        assert_eq!(inserted(&dir), [3]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_drop_the_page_list_cannot_take_says_so_and_opens_no_tab(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = list_shown("list-drop-refused", cx);
        let (opened, notices) = drop_on_list(&dir, &view, &["notes.docx"], cx);
        assert!(opened.is_empty(), "opened as tabs instead: {opened:?}");
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("notes.docx"), "{notices:?}");

        view.update(cx, |viewer, _| viewer.editor.set_busy_for_test(true));
        let (opened, notices) = drop_on_list(&dir, &view, &["b.pdf", "notes.docx"], cx);
        assert!(opened.is_empty(), "opened as tabs instead: {opened:?}");
        assert_eq!(notices, ["The document is busy. Try again in a moment."]);
        assert!(inserted(&dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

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
                .choose_copy(
                    std::time::SystemTime::now(),
                    dir.join("pages.pdf"),
                    &Default::default(),
                )
                .unwrap();
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, cx| {
                let generation = shared.generation;
                shared
                    .extract(
                        vec![0],
                        generation,
                        crate::output::ExtractOptions::default(),
                        copy,
                        source,
                        cx,
                    )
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
                viewer.extract_pages_with_options(targets, Default::default(), None, cx);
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
    fn a_completed_extract_name_collision_is_in_the_notice_title(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("extract-taken", cx);
        cx.executor().allow_parking();
        let dir = dir.canonicalize().unwrap();
        let taken = dir.join("taken.pdf");
        std::fs::write(&taken, b"original").unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("store")).unwrap());
            view.update(cx, |viewer, cx| {
                let targets = viewer.page_targets();
                viewer.extract_pages_with_options(targets, Default::default(), None, cx);
            })
        });
        cx.simulate_new_path_selection(|_| Some(dir.join("taken")));
        cx.run_until_parked();
        assert_eq!(std::fs::read(taken).unwrap(), b"original");
        view.update(cx, |viewer, cx| {
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|toast| toast.id.as_ref() == "viewer-editor-t")
                .unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert_eq!(
                toast.title.as_ref(),
                strings.text("errors.export.nameTaken")
            );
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
            assert!(toast.details.is_none());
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
            let saved = Written {
                losses: Vec::new(),
                signature_warning: false,
                path: std::env::temp_dir().join("extracted-p2.pdf"),
                content: String::new(),
            };
            viewer.finish_extract_pages(Ok(saved.clone()), cx);
            let unsigned = viewer.collect_toasts("tab-1", &cx.entity(), cx);
            assert!(
                unsigned
                    .iter()
                    .find(|t| t.tone == ToastTone::Success)
                    .unwrap()
                    .description
                    .is_none()
            );
            viewer.finish_extract_pages(
                Ok(Written {
                    signature_warning: true,
                    ..saved
                }),
                cx,
            );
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
            assert_eq!(
                success.description.as_deref(),
                Some(
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("pageOps.rewrittenSignatures")
                )
            );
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
    fn a_running_insertion_counts_and_cancels(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("insert-cancel", cx);
        let toast = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |viewer, cx| {
                let mut toasts = viewer.collect_toasts("t", &view, cx);
                assert_eq!(toasts.len(), 1, "one notice at a time");
                toasts.remove(0)
            })
        };
        let words = |item: &ui::ToastItem| item.phase.clone().unwrap().1;
        let stop = Stop::default();
        view.update(cx, |viewer, _| {
            viewer.inserting = Some(Inserting {
                stop: stop.clone(),
                at: Progress::new(3),
            });
        });
        assert_eq!(words(&toast(cx)), "Reading pages…");
        let engine = crate::engine::Progress {
            completed: 1,
            total: 3,
            phase: Some("pages".into()),
            page: Some(4),
            input: Some(1),
            pages: Some(8),
        };
        let mut counter = combine_progress::Counter::new(3);
        let at = counter.engine(&engine, &mut Default::default(), std::time::Instant::now());
        view.update(cx, |viewer, _| viewer.inserting.as_mut().unwrap().at = at);
        let shown = toast(cx);
        assert_eq!(words(&shown), "Page 4 of 8 · File 2 of 3");
        assert_eq!(shown.progress_percent, Some(50));
        assert!(!shown.dismissible);
        assert_eq!(shown.actions.len(), 1);

        // Once the document takes the pages, Cancel would promise too much.
        let finishing = Progress::finishing(3);
        view.update(cx, |viewer, _| {
            viewer.inserting.as_mut().unwrap().at = finishing
        });
        assert!(toast(cx).actions.is_empty());

        cx.update(|window, cx| (shown.actions[0].on_click)(window, cx));
        assert!(stop.stopped());
        let stopping = toast(cx);
        assert_eq!(stopping.description.as_deref(), Some("Canceling…"));
        assert!(stopping.actions.is_empty());

        view.update(cx, |viewer, cx| {
            viewer.inserting = None;
            viewer.finish_page_op("insert", Err(Error::new("cancelled", "Cancelled")), cx);
        });
        let ended = toast(cx);
        assert_eq!(ended.tone, ui::ToastTone::Info);
        assert_eq!(
            ended.title.as_ref(),
            "Page operation canceled. The document is unchanged."
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The document takes the next operation before the view hears that the last one ended.
    #[gpui::test]
    fn a_late_end_of_a_cancelled_insertion_leaves_the_next_one_its_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("insert-late-end", cx);
        let first = view.update(cx, |viewer, cx| {
            let op = PageOp::Insert {
                after: 0,
                sources: vec![dir.join("first.pdf")],
            };
            viewer.run_page_op(op, viewer.shown_generation(), cx);
            viewer.inserting.as_ref().expect("it runs").stop.clone()
        });
        first.stop();
        let shared = view.read_with(cx, |viewer, _| viewer.shared().unwrap().clone());
        let second = Stop::default();
        // The next insertion begins as soon as the document is free, and still runs at the end of the test.
        let next = cx.update(|_, cx| {
            let (view, first, second) = (view.clone(), first.clone(), second.clone());
            cx.observe(&shared, move |shared, cx| {
                if shared.read(cx).paging() {
                    return;
                }
                view.update(cx, |viewer, _| {
                    let running = viewer.inserting.replace(Inserting {
                        stop: second.clone(),
                        at: Progress::new(1),
                    });
                    assert!(
                        running.is_some_and(|running| running.stop.same(&first)),
                        "the view had already heard of the end"
                    );
                });
            })
        });
        cx.run_until_parked();
        drop(next);
        view.read_with(cx, |viewer, _| {
            let notice = viewer.editor.feedback_state().map(|notice| notice.key());
            assert_eq!(notice, Some("pageOps.canceled"), "the first one ended");
            let running = viewer.inserting.as_ref();
            assert!(
                running.is_some_and(|running| running.stop.same(&second)),
                "the end of the first insertion took the notice of the second"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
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
                if matches!(event, super::super::TabEvent::InsertLost(_)) {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
        });

        // Single PDF or raster-only insert with no text loss stays silent.
        view.update(cx, |viewer, cx| {
            viewer.finish_page_op(
                "insert",
                Ok(Paged::Done {
                    losses: Vec::new(),
                    change: crate::pilot_edit::Committed {
                        before: 0,
                        after: 1,
                    },
                }),
                cx,
            );
        });
        assert_eq!(emitted.load(Ordering::SeqCst), 0);

        // Cancelled or failed insert never emits the warning.
        view.update(cx, |viewer, cx| {
            viewer.finish_page_op("insert", Err(Error::new("cancelled", "Cancelled")), cx);
            viewer.finish_page_op("insert", Err(Error::new("insert", "failed")), cx);
        });
        assert_eq!(emitted.load(Ordering::SeqCst), 0);

        // Committed insert whose DjVu text was not preserved emits the warning once.
        view.update(cx, |viewer, cx| {
            viewer.finish_page_op(
                "insert",
                Ok(Paged::Done {
                    losses: vec![crate::pilot_edit::combine::FileLoss {
                        file: "book.djvu".into(),
                        lost: crate::pilot_edit::combine::Lost::Text(vec![1]),
                    }],
                    change: crate::pilot_edit::Committed {
                        before: 1,
                        after: 2,
                    },
                }),
                cx,
            );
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
                        ..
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

    #[gpui::test]
    fn page_op_failed_reports_online_only_without_save_actions(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("page-op-online-only", cx);
        view.update(cx, |viewer, cx| {
            viewer.page_op_failed(
                "insert",
                &Error::new("online-only-part", "component read timed out"),
                cx,
            );
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.file.partDownloadFailed")
            );
            assert!(viewer.editor.feedback_detail().is_none());
            viewer.page_op_failed("insert", &Error::new("online-only", "remote.pdf"), cx);
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("errors.file.onlineOnly")
            );
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-editor-t")
                .unwrap();
            assert!(
                toast.actions.is_empty(),
                "non-save online-only notice must not attach Save Retry / Save As buttons"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_page_undo_says_so_itself_and_ignores_a_second_click(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("undo-runs", cx);
        cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.record_rotation_for_test(viewer.pages(), Default::default());
            let content = edits.content();
            assert!(viewer.commit_edits(edits, cx));
            viewer.record_undo_notice(content, "pageOps.rotatedDone", true, Some(1));
        });
        cx.run_until_parked();
        let refused = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = refused.clone();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            cx.subscribe(&view, move |_, event: &crate::viewport::TabEvent, _| {
                if let crate::viewport::TabEvent::CommandRefused(_) = event {
                    seen.set(true);
                }
            })
            .detach();
        });
        let undo = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|b| b.0 == "undo")
                .unwrap()
                .1
        });
        // Unlike `simulate_click`, this does not let the work end.
        let click = |cx: &mut gpui::VisualTestContext| {
            let (position, button) = (undo.center(), gpui::MouseButton::Left);
            let events = [
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    position,
                    button,
                    click_count: 1,
                    ..Default::default()
                }),
                gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                    position,
                    button,
                    click_count: 1,
                    ..Default::default()
                }),
            ];
            for event in events {
                cx.update(|window, cx| {
                    window.dispatch_event(event, cx);
                    window.draw(cx).clear(cx);
                });
            }
        };
        let titles = |cx: &gpui::App| -> Vec<String> {
            let toasts = view.read(cx).collect_toasts("undo", &view, cx);
            toasts.iter().map(|toast| toast.title.to_string()).collect()
        };
        assert_eq!(cx.read(titles), ["Rotated 1 page"]);
        click(cx);
        assert!(cx.read(titles).is_empty());
        view.update(cx, |viewer, cx| {
            viewer
                .working_loading
                .force_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
            cx.notify();
        });
        click(cx);
        assert_eq!(cx.read(titles), ["Undoing…"]);
        assert!(!refused.get());
        // The inert reader has no stored revision, so this one fails and is offered again.
        cx.run_until_parked();
        assert!(cx.read(titles).contains(&"Rotated 1 page".to_owned()));
        assert!(!cx.read(titles).contains(&"Undoing…".to_owned()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn failed_page_undo_keeps_the_action(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("retry-undo", cx);
        view.update(cx, |viewer, cx| {
            // The inert reader has history but no stored revision to restore.
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.record_rotation_for_test(viewer.pages(), Default::default());
            let content = edits.content();
            assert!(viewer.commit_edits(edits, cx));
            viewer.record_undo_notice(content, "pageOps.rotatedDone", true, Some(1));
        });
        let action = |cx: &gpui::App| {
            view.read(cx)
                .collect_toasts("retry", &view, cx)
                .into_iter()
                .find(|t| t.title.as_ref() == "Rotated 1 page")
                .and_then(|t| t.actions.into_iter().next())
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.controls.start_page_shown = true;
                viewer.status = crate::viewport::Status::Presenting;
                assert!(
                    !Action::Reader(Command::Undo)
                        .state(viewer.focus_state(window, cx))
                        .enabled
                );
                assert!(
                    !viewer
                        .collect_toasts("retry", &view, cx)
                        .iter()
                        .any(|t| t.title.as_ref() == "Rotated 1 page")
                );
                viewer.commit_open(cx);
            });
            (action(cx).unwrap().on_click)(window, cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(view.read(cx).editor.feedback_detail().is_some());
            assert!(action(cx).is_some());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    #[ignore = "requires matching evb-engine beside the test executable"]
    fn page_edits_offer_undo_for_the_committed_change(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::{install, test_options};
        use std::time::{Duration, Instant};

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
        install(cx, Some(dir.path().to_owned()), Some(store));
        let path = dir.path().join("pages.pdf");
        // Distinct widths make the page order observable without changing PDF offsets.
        let mut pdf = crate::whiteboard::build_blank_pdf(4);
        for n in 1..=4 {
            let at = pdf.windows(7).position(|w| w == b"595 842").unwrap();
            pdf[at + 2] = b'0' + n;
        }
        std::fs::write(&path, pdf).unwrap();
        let (view, cx) = cx
            .add_window_view(|window, cx| Viewer::new(test_options(), "pages".into(), window, cx));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.open_path(path, cx));
        });
        let wait = |cx: &mut gpui::VisualTestContext,
                    operation: &str,
                    ready: &dyn Fn(&Viewer, &gpui::App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                if cx.read(|cx| ready(view.read(cx), cx)) {
                    break;
                }
                if Instant::now() >= deadline {
                    cx.read(|cx| {
                        let v = view.read(cx);
                        let doc = v.shared().map(|owner| owner.read(cx));
                        panic!("{operation} did not settle: editable={} reopening={} shown_generation={} shared_generation={:?} pages_blocked={:?} feedback={:?} detail={:?}",
                            v.editable(), v.reopening(), v.shown_generation(), doc.map(|d| d.generation),
                            doc.and_then(|d| d.pages_blocked()), v.editor.feedback_state().map(|n| n.key()), v.editor.feedback_detail());
                    });
                }
                std::thread::yield_now();
            }
        };
        let settled = |viewer: &Viewer, cx: &gpui::App| {
            viewer.editable()
                && !viewer.reopening()
                && viewer.shared().is_some_and(|owner| {
                    let doc = owner.read(cx);
                    doc.generation == viewer.shown_generation() && doc.pages_blocked().is_none()
                })
        };
        // The document is editable before the first frame replaces Start and enables Undo.
        wait(cx, "Open PDF", &|v, cx| {
            matches!(v.status, crate::viewport::Status::Open) && settled(v, cx)
        });
        let original = cx.read(|cx| view.read(cx).pages().to_vec());
        assert_eq!(original.len(), 4);
        let mut previous = None;
        for (title, order) in [
            ("Deleted 2 pages", &[1, 3][..]),
            ("Moved 1 page", &[1, 0, 2, 3]),
            ("Moved 2 pages", &[2, 3, 0, 1]),
            ("Rotated 3 pages", &[0, 1, 2, 3]),
        ] {
            let before = cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let generation = viewer.shown_generation();
                    let targets = |pages| Targets { pages, generation };
                    match title {
                        "Deleted 2 pages" => viewer.delete_pages(targets(vec![0, 2]), None, cx),
                        "Moved 1 page" => viewer.move_pages_by(true, targets(vec![0]), cx),
                        "Moved 2 pages" => viewer.drop_pages(targets(vec![0, 1]), 4, window, cx),
                        _ => viewer.rotate_pages(true, targets(vec![0, 1, 2]), None, cx),
                    }
                    generation
                })
            });
            wait(cx, title, &|v, cx| {
                v.shown_generation() > before && settled(v, cx)
            });
            let (after, undo) = cx.read(|cx| {
                let viewer = view.read(cx);
                let mut expected: Vec<_> = order.iter().map(|&i: &usize| original[i]).collect();
                if title == "Rotated 3 pages" {
                    for page in &mut expected[..3] {
                        page.rotation = 90;
                    }
                }
                assert_eq!(viewer.pages(), expected, "{title}");
                let toast = viewer
                    .collect_toasts("pages", &view, cx)
                    .into_iter()
                    .find(|toast| toast.title.as_ref() == title)
                    .expect("completion");
                assert_eq!(toast.title.as_ref(), title);
                assert_eq!(toast.actions.len(), 1, "{title}");
                (viewer.shown_generation(), toast.actions[0].on_click.clone())
            });
            // A click queued from the previous operation must leave this one intact.
            if let Some(stale) = previous.replace(undo.clone()) {
                cx.update(|window, cx| stale(window, cx));
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    assert_eq!(viewer.shown_generation(), after);
                    assert!(settled(viewer, cx));
                    assert!(
                        viewer
                            .collect_toasts("pages", &view, cx)
                            .iter()
                            .any(|t| t.title.as_ref() == title)
                    );
                });
            }
            cx.update(|window, cx| undo(window, cx));
            wait(cx, &format!("Undo {title}"), &|v, cx| {
                v.shown_generation() > after && settled(v, cx)
            });
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.pages(), original, "Undo {title}");
                assert!(
                    viewer
                        .collect_toasts("pages", &view, cx)
                        .iter()
                        .all(|toast| toast.title.as_ref() != title)
                );
            });
        }
        let before = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shown_generation();
                viewer.rail.selection.clear();
                viewer.rail.selection.toggle(1);
                viewer.rail.selection.toggle(3);
                viewer.page = 1;
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::InsertBlankPage, Origin::Menu, target, window, cx);
                generation
            })
        });
        wait(cx, "Insert Blank Page", &|v, cx| {
            v.shown_generation() > before && settled(v, cx)
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            let mut expected = original.clone();
            expected.insert(3, original[2]);
            assert_eq!(viewer.pages(), expected);
            assert_eq!(viewer.page, 4);
        });
    }

    #[gpui::test]
    fn blank_page_is_available_beside_the_selected_thumbnails(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            let focus = viewer.focus_state(window, cx);
            let entries = viewer.page_menu_entries(viewer.page_targets_at(2), focus, cx);
            assert!(entries.iter().any(|entry| {
                matches!(entry, ui::MenuEntry::Item(item)
                    if item.label.as_ref() == "Insert Blank Page" && !item.disabled)
            }));
        });
    }

    /// One owner (`Action::state`) decides Delete Pages across global menu, More Tools, page
    /// context menu, selection bar, Delete key, and Assistant for editable PDF, read-only PDF,
    /// DjVu, and a one-page PDF.
    #[gpui::test]
    fn delete_pages_follows_action_state_across_every_surface(cx: &mut gpui::TestAppContext) {
        use crate::{
            shell::{
                catalog::Strings,
                menus::{self, MenuContext},
            },
            viewport::{agent::Run, tab::Panel},
        };
        use std::collections::BTreeMap;

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Kind {
            EditablePdf,
            ReadOnlyPdf,
            Djvu,
        }

        fn menu_delete_disabled(focus: Focus) -> Option<bool> {
            let strings = Strings::default();
            let menus = menus::build(
                MenuContext {
                    is_mac: false,
                    has_window: true,
                    focus,
                    text_edit: None,
                    scan_undo: false,
                    scan_redo: false,
                    updates_supported: false,
                    recent: Vec::new(),
                    move_targets: Vec::new(),
                    merge_targets: Vec::new(),
                    has_other_windows: false,
                },
                &strings,
            );
            fn walk(items: &[gpui::MenuItem]) -> Option<bool> {
                for item in items {
                    match item {
                        gpui::MenuItem::Action {
                            action, disabled, ..
                        } if Action::from_gpui_action(action.as_ref())
                            == Some(Action::DeletePages) =>
                        {
                            return Some(*disabled);
                        }
                        gpui::MenuItem::Submenu(sub) => {
                            if let Some(found) = walk(&sub.items) {
                                return Some(found);
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            menus.iter().find_map(|m| walk(&m.items))
        }

        let cases = [
            ("editable-pdf", Kind::EditablePdf, 3usize),
            ("readonly-pdf", Kind::ReadOnlyPdf, 3),
            ("djvu", Kind::Djvu, 3),
            ("one-page-pdf", Kind::EditablePdf, 1),
        ];

        for (label, kind, total) in cases {
            let (dir, view, cx) = match kind {
                Kind::EditablePdf => crate::viewport::tab::tests::editable_tab(label, cx),
                Kind::ReadOnlyPdf | Kind::Djvu => {
                    crate::viewport::tab::tests::uneditable_tab(label, cx)
                }
            };
            cx.simulate_accessibility_activation();
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    if kind == Kind::Djvu {
                        viewer.become_djvu_for_test(cx);
                    }
                    if let Some(doc) = viewer.document.as_mut() {
                        doc.pages.truncate(total);
                    }
                    viewer.toggle_sidebar(window, cx);
                    viewer.show_sidebar_panel(Panel::Pages, window, cx);
                });
            });

            let counts: &[usize] = if total > 1 { &[0, total, 1] } else { &[0, 1] };
            for &selected in counts {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.rail.selection.pages = (1..=selected).collect();
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();

                let expected_selected =
                    kind == Kind::EditablePdf && selected > 0 && selected < total;

                cx.update(|window, cx| {
                    let focus = view.read(cx).focus_state(window, cx);
                    let page_targets = view.read(cx).page_targets_at(1);
                    let expected_page_menu = kind == Kind::EditablePdf
                        && !page_targets.pages.is_empty()
                        && page_targets.pages.len() < total;

                    // 1. Global Pages menu.
                    let menu_disabled = menu_delete_disabled(focus);
                    assert_eq!(
                        menu_disabled,
                        Some(!expected_selected),
                        "{label} sel={selected} menu"
                    );

                    // 2. More Tools.
                    let more_disabled =
                        view.read(cx)
                            .more_tools_action_disabled(Action::DeletePages, window, cx);
                    if kind == Kind::Djvu {
                        assert_eq!(more_disabled, None, "{label} sel={selected} more-tools");
                    } else {
                        assert_eq!(
                            more_disabled,
                            Some(!expected_selected),
                            "{label} sel={selected} more-tools"
                        );
                    }

                    // 3. Right-click page menu on page 1.
                    let entries = view.read(cx).page_menu_entries(page_targets, focus, cx);
                    let page_menu_disabled = entries
                        .iter()
                        .find_map(|entry| match entry {
                            ui::MenuEntry::Item(item)
                                if matches!(
                                    item.value,
                                    Choice::Command {
                                        action: Action::DeletePages,
                                        ..
                                    }
                                ) =>
                            {
                                Some(item.disabled)
                            }
                            _ => None,
                        })
                        .expect("page menu has Delete Pages row");
                    assert_eq!(
                        page_menu_disabled, !expected_page_menu,
                        "{label} sel={selected} page-menu"
                    );

                    // 4. Selection bar (when at least one page is selected).
                    if selected > 0 {
                        let tree: serde_json::Value =
                            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                        let disabled: BTreeMap<String, bool> = tree["nodes"]
                            .as_object()
                            .unwrap()
                            .values()
                            .filter_map(|node| {
                                let name = node["aria"]["label"].as_str()?;
                                let clickable = node["aria"]["on_action"]
                                    .as_array()
                                    .is_some_and(|actions| actions.iter().any(|a| a == "Click"));
                                Some((name.to_owned(), !clickable))
                            })
                            .collect();
                        let strings = &cx.global::<Settings>().active.strings;
                        assert_eq!(
                            disabled.get(strings.text("pageOps.deletePages")),
                            Some(&!expected_selected),
                            "{label} sel={selected} bar delete"
                        );
                        assert_eq!(
                            disabled.get(strings.text("pageOps.rotateCw")),
                            Some(&(kind != Kind::EditablePdf)),
                            "{label} sel={selected} bar rotate"
                        );
                        assert_eq!(
                            disabled.get(strings.text("pageOps.extractPages")),
                            Some(&(kind != Kind::EditablePdf)),
                            "{label} sel={selected} bar extract"
                        );
                        assert_eq!(
                            disabled.get(strings.text("pageOps.exportPages")),
                            Some(&false),
                            "{label} sel={selected} bar export"
                        );
                    }

                    // 5. Delete key: disabled combinations must neither start paging nor toast.
                    if !expected_selected {
                        view.update(cx, |viewer, cx| {
                            let target = viewer.document.as_ref().map(|d| d.id);
                            viewer.dispatch(
                                Action::DeletePages,
                                Origin::Keyboard,
                                target,
                                window,
                                cx,
                            );
                        });
                        let notice_none = view.update(cx, |viewer, cx| viewer.notice(cx).is_none());
                        let viewer = view.read(cx);
                        assert!(
                            !viewer.shared().is_some_and(|s| s.read(cx).paging()),
                            "{label} sel={selected} key must not start paging"
                        );
                        assert!(
                            notice_none,
                            "{label} sel={selected} key must not show error notice"
                        );
                    } else {
                        assert!(
                            Action::DeletePages.state(focus).enabled,
                            "{label} sel={selected} key must be enabled"
                        );
                    }

                    // 6. Assistant `page_ops.delete_selected`.
                    let agent = view.update(cx, |viewer, cx| {
                        viewer.agent_action(
                            "page_ops.delete_selected",
                            &serde_json::Map::new(),
                            false,
                            window,
                            cx,
                        )
                    });
                    match (kind, expected_selected) {
                        (Kind::Djvu, _) => match agent {
                            Ok(Run::Done(value)) => {
                                assert_eq!(
                                    value["blocked"], true,
                                    "{label} sel={selected} assistant djvu"
                                );
                            }
                            Ok(_) => panic!("{label} sel={selected} assistant djvu started"),
                            Err(err) => panic!("{label} sel={selected} assistant djvu err: {err}"),
                        },
                        (_, true) => assert!(
                            matches!(agent, Ok(Run::Change(_, _))),
                            "{label} sel={selected} assistant should start"
                        ),
                        (_, false) => assert!(
                            agent.is_err(),
                            "{label} sel={selected} assistant should refuse"
                        ),
                    }
                });
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Selection bar honors the 300 ms visual busy delay so short work never flickers buttons
    /// grey, and right-clicking Delete on a one-page PDF while OCR runs never stops OCR.
    #[gpui::test]
    fn selection_bar_keeps_busy_delay_and_one_page_delete_keeps_ocr_running(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::Panel;
        use std::time::Duration;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("bar-delay-and-one-page-ocr", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Pages, window, cx);
                viewer.rail.selection.toggle(1);
                if let Some(shared) = viewer.shared().cloned() {
                    shared.update(cx, |doc, _| doc.saving = true);
                }
                viewer.sync_loading_delays(cx);
                // Drawing the accessibility tree can itself take longer than the grace period.
                viewer.force_busy_elapsed_for_test(Duration::from_millis(299));
            });
            window.draw(cx).clear(cx);
        });

        let bar_disabled = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let tree: serde_json::Value =
                    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                let strings = &cx.global::<Settings>().active.strings;
                let delete_label = strings.text("pageOps.deletePages");
                let rotate_label = strings.text("pageOps.rotateCw");
                let find = |wanted: &str| {
                    tree["nodes"]
                        .as_object()
                        .unwrap()
                        .values()
                        .find(|n| n["aria"]["label"].as_str() == Some(wanted))
                        .map(|n| {
                            !n["aria"]["on_action"]
                                .as_array()
                                .is_some_and(|actions| actions.iter().any(|a| a == "Click"))
                        })
                };
                (find(delete_label), find(rotate_label))
            })
        };

        // Within the 300 ms grace period: buttons stay visually enabled (no grey flicker).
        assert_eq!(bar_disabled(cx), (Some(false), Some(false)));

        // At 300 ms: buttons turn disabled.
        view.update(cx, |viewer, cx| {
            viewer.force_busy_elapsed_for_test(Duration::from_millis(300));
            cx.notify();
        });
        assert_eq!(bar_disabled(cx), (Some(true), Some(true)));

        // One-page PDF with running OCR: right-click Delete is disabled and dispatching it
        // directly neither prompts to stop OCR nor cancels OCR nor flashes an error toast.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(shared) = viewer.shared().cloned() {
                    shared.update(cx, |doc, cx| {
                        doc.saving = false;
                        doc.ocr.begin(crate::ocr::session::Run::new(
                            Default::default(),
                            crate::ocr::chooser::Pages::All { count: 1 },
                            Default::default(),
                        ));
                        cx.notify();
                    });
                }
                if let Some(doc) = viewer.document.as_mut() {
                    doc.pages.truncate(1);
                }
                viewer.rail.selection.clear();
                let targets = viewer.page_targets_at(1);
                let focus = viewer.focus_state(window, cx);
                let entries = viewer.page_menu_entries(targets.clone(), focus, cx);
                let disabled = entries.iter().find_map(|entry| match entry {
                    ui::MenuEntry::Item(item)
                        if matches!(
                            item.value,
                            Choice::Command {
                                action: Action::DeletePages,
                                ..
                            }
                        ) =>
                    {
                        Some(item.disabled)
                    }
                    _ => None,
                });
                assert_eq!(disabled, Some(true));

                let target = viewer.document.as_ref().map(|d| d.id);
                viewer.dispatch_for(
                    Action::DeletePages,
                    (Origin::Menu, None, None),
                    target,
                    Some(targets),
                    window,
                    cx,
                );
                assert!(
                    viewer.controls.dialog_kind().is_none(),
                    "must not ask to stop OCR"
                );
                assert!(
                    viewer.notice(cx).is_none(),
                    "must not show delete-all error"
                );
                assert!(
                    viewer.shared().is_some_and(|s| s.read(cx).ocr.active()),
                    "OCR must keep running"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
