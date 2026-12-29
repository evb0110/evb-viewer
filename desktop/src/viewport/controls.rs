//! Reader-facing effects. Every entry point goes through dispatch with its
//! original document target, including a menu left open during a save.
use super::{
    Opened, PilotEdit, Source, Status, Viewer, Zoom,
    bookmarks::RowTarget,
    context_menu::{BookmarkChoice, CanvasChoice},
    export::annotations::TakeOut,
    pages::Targets,
    step_zoom,
};
use crate::{
    application::{self, update},
    field::Field,
    jobs::files,
    shell::{
        self,
        catalog::{Command, NoticeText},
        commands::{Action, Composition, Focus, Origin},
        settings::{Settings, ZOOMS},
    },
    ui,
    workspace::{
        close::{Changes, Confirmations, Decision, Job, Scope},
        session,
    },
};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, KeyDownEvent, Subscription,
    Window, prelude::*,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static UNDO_NOTICE_SEQ: AtomicU64 = AtomicU64::new(1);

/// One Undo action per view, valid only for this change to the document.
#[derive(Clone, Copy)]
pub(super) struct UndoNotice {
    pub(super) seq: u64,
    pub(super) content: u64,
    pub(super) pages: Option<(&'static str, usize)>,
}

#[cfg(test)]
mod a11y_tests;
mod agent_save;
mod combine;
mod crop;
mod equalize;
mod extract;
mod more_tools;
pub(in crate::viewport) mod numbering;
mod ocr;
mod optimize;
mod output;
mod protected;
mod save_log;
mod settings_page;
pub(crate) use settings_page::AboutFrom;
pub(super) mod status_bar;
mod stop_ocr;
mod task_manager_page;
mod view;
pub(crate) use agent_save::AgentSaveAnswer;
pub(super) use protected::Saving;
pub(super) use stop_ocr::AfterOcr;
#[cfg(test)]
pub(super) use view::capture_text;

/// Stable's Annotate dropdown, also reachable through More when the toolbar folds.
const ANNOTATE_MENU: &[Action] = {
    use Action::*;
    &[
        Draw,
        TextBox,
        Reader(Command::QuickNote),
        Highlight,
        Underline,
        StrikeOut,
        Squiggly,
        Rectangle,
        Circle,
        Line,
        Arrow,
        Image,
        PasteImage,
        Edit,
    ]
};

const SCAN_OCR_MENU: &[Action] = &[
    Action::Reader(Command::ScanCleanup),
    Action::Reader(Command::Ocr),
    Action::Reader(Command::ToggleTextReview),
];

/// What a menu row acts on, captured when the menu opened.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Choice {
    Command {
        action: Action,
        target: Option<u64>,
        /// The pages its page commands act on, taken when the menu opened (T1).
        pages: Option<Targets>,
    },
    /// A window or application command with no reader action: a recent file, another window.
    Dispatch(Dispatch),
    /// A row of a list the window shows on this view, such as a tab's menu (W17). The chosen row
    /// goes back to the window as `TabEvent::Chosen`.
    Row(usize),
    /// A canvas point context-menu action captured at right-click / Shift+F10 time (C3).
    Canvas(CanvasChoice),
    /// An outline (bookmark) context-menu action captured at right-click / Shift+F10 time (C3).
    Bookmark(RowTarget, BookmarkChoice),
    SelectAllPages,
    InvertPageSelection,
    /// Toggle "Keep tool on" from the Annotations panel's `"…"` menu.
    ToggleKeepToolActive,
    /// Copy or save the annotations the list shows.
    TakeOut(TakeOut),
    /// Open the workspace Split view menu (used when Split view folds into `More tools`).
    SplitView,
}

/// A GPUI action a menu row dispatches from the view.
pub(super) struct Dispatch(Box<dyn gpui::Action>);

impl Clone for Dispatch {
    fn clone(&self) -> Self {
        Self(self.0.boxed_clone())
    }
}

impl PartialEq for Dispatch {
    fn eq(&self, other: &Self) -> bool {
        self.0.partial_eq(other.0.as_ref())
    }
}

impl std::fmt::Debug for Dispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name())
    }
}

/// A row of a list the window shows on a view's menu (W17).
pub(crate) struct ChoiceRow {
    pub label: String,
    pub disabled: bool,
    /// A `ph:` icon name, or empty.
    pub icon: &'static str,
    /// Rows of one section sit between separators.
    pub section: u8,
}

/// Keep the choices stable while a close question is on screen.
enum CloseSave {
    Current,
    Copy { original: Option<PathBuf> },
}

impl CloseSave {
    fn discard_row(&self, changes: &Changes) -> usize {
        if changes.without_save() {
            1
        } else if matches!(self, Self::Copy { original: Some(_) }) {
            3
        } else {
            2
        }
    }
}

enum Panel {
    ClearRecent,
    Updates {
        /// Keyboard-focused footer action (tracked by identity so phase changes
        /// never retarget a delayed Enter onto Install).
        selected: Option<update::DialogAction>,
    },
    ConfirmClose {
        save: CloseSave,
        target: u64,
        scope: Scope,
        changes: Changes,
    },
    /// A12 (M20): OCR of the document.
    Ocr(Box<ocr::OcrDialog>),
    /// A page change or a Save would waste the OCR that runs.
    StopOcr(stop_ocr::StopOcrDialog),
    /// A03 (M18): crop margins and the pages they apply to.
    Crop(crop::CropDialog),
    /// Extract Pages options when document-wide attachments or metadata are present (#3578).
    Extract(extract::ExtractDialog),
    /// D49 (Next only): Make Pages the Same Size.
    Equalize(Box<equalize::EqualizeDialog>),
    Output(Box<output::OutputDialog>),
    PrintConfirm {
        prepared: Box<crate::output::Prepared>,
        queues: Vec<String>,
        chosen: usize,
        footer_selected: Option<usize>,
    },
    /// M18: the password of a protected PDF.
    Password(protected::PasswordDialog),
    /// M18: a Save of a protected PDF writes it without the protection.
    Unprotected(protected::UnprotectedDialog),
    /// The Assistant wants to save over the file without pages it removed.
    AgentSave(agent_save::AgentSaveDialog),
    /// A14 (M18): Optimize PDF.
    Optimize(Box<optimize::OptimizeDialog>),
    /// Searchable "More tools" directory sheet (`CompactTaskMenu.vue`).
    MoreTools(Box<more_tools::MoreToolsDialog>),
    /// Save diagnostic log for a chosen period.
    SaveLog(Box<save_log::SaveLogDialog>),
}

struct Dialog {
    panel: Panel,
    /// Keeps the panel and its accessible descendants stable until dismissal.
    /// Orca retires their identities at that point, even if the same menu opens again.
    focus: FocusHandle,
    previous: FocusHandle,
    selected: usize,
    scroll: gpui::ScrollHandle,
    /// An Undo (false) or Redo (true) asked for while the Close question is open: it takes effect
    /// after Cancel, as in Electron (E018).
    deferred: Option<bool>,
}

struct PageEditor {
    field: Entity<Field>,
    synced_page: usize,
    synced_text: String,
    /// Drawn over the pages, because fullscreen has no toolbar.
    fullscreen: bool,
    _blur: Subscription,
}

struct ZoomPopover {
    field: Entity<Field>,
    focus: FocusHandle,
    synced_percent: String,
    _focus: Subscription,
    _blur: Subscription,
    _shown: ui::menu::Shown,
}

/// How a copied selection reads: its lines as they stand, joined into paragraphs, or joined and
/// followed by the pages it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CopyForm {
    Lines,
    Paragraphs,
    WithPage,
}

/// Where keyboard focus goes when an inline toolbar editor or popover closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusReturn {
    None,
    Page,
    Button,
}

pub(super) struct Controls {
    dialog: Option<Dialog>,
    parked: Parked,
    /// Container focus handle for `#reader-toolbar` (not a tab stop) so plain
    /// PageDown/PageUp/Home/End turn pages whenever any toolbar button has focus.
    pub(super) toolbar_focus: FocusHandle,
    /// Last focused button inside `#reader-toolbar`, used to rescue focus to
    /// `Viewer::focus` if that button becomes disabled or folds away while focused.
    pub(super) toolbar_focused: Option<FocusHandle>,
    /// Inline toolbar page-number editor (`PdfPageDropdown.vue`).
    page_editor: Option<PageEditor>,
    label_width: std::cell::RefCell<Option<(crate::page_labels::PageLabels, f32, u32, f32)>>,
    /// Focus handle of the toolbar page button so Escape returns focus there.
    page_button_focus: FocusHandle,
    /// Anchored zoom popover with presets and inline custom zoom input (`PdfZoomDropdown.vue`).
    zoom_popover: Option<ZoomPopover>,
    /// Focus handle of the toolbar zoom trigger button.
    zoom_button_focus: FocusHandle,
    /// The view's one anchored menu: the application, tab and page menus (C3).
    menu: Option<(Entity<ui::Menu<Choice>>, gpui::Subscription)>,
    /// Notifies `Viewer` (and therefore `SharedToolbar`) whenever the menu closes via
    /// Escape, Tab, or an outside click, including in fullscreen.
    menu_closed: Option<gpui::Subscription>,
    /// The button the open menu belongs to, so a second press on it only closes the menu.
    pub(super) menu_trigger: Option<&'static str>,
    /// Focus captured before opening the anchored menu, restored before dispatching OS text actions.
    menu_focus: Option<FocusHandle>,
    /// Set when the document's page set changes while a menu may be open; cleared and closed on
    /// the next render so stale menus never stay on screen (C3).
    menu_stale: bool,
    /// Where the next application menu opens when not under the toolbar's Menu button.
    app_menu_at: Option<ui::MenuAnchor>,
    picker: bool,
    error: Option<(&'static str, Option<PathBuf>, Option<String>)>,
    /// Failure or partial-copy notice when multi-page selection copy could not read all pages.
    copy_notice: Option<(NoticeText, Option<String>)>,
    /// In-flight background portioned Copy task for multi-page PDF selections.
    copy_task: Option<gpui::Task<()>>,
    /// A close waiting on the Save its question chose: it goes on once the Save publishes.
    pub(super) closing: Option<(Scope, Changes)>,
    /// What waits for the window to ask whether to stop OCR.
    after_ocr: Option<stop_ocr::AfterOcr>,
    /// Settings rendered as a page inside this tab (C8, W25).
    settings_page: Option<settings_page::SettingsPage>,
    shown_update: Option<update::StateSummary>,
    /// Combine Files to PDF rendered as a page inside this tab.
    combine_page: Option<combine::CombinePage>,
    /// Task Manager rendered as a page inside this tab.
    task_manager_page: Option<task_manager_page::TaskManagerPage>,
    /// Completion toast state for D49 Make Pages the Same Size.
    equalize_notice: Option<equalize::EqualizeNotice>,
    pub(super) undo_notice: Option<UndoNotice>,
    /// Start page recent-files search input (C8, W10).
    recent_search: Option<(Entity<ui::SearchField>, Subscription)>,
    recent_scroll: gpui::ScrollHandle,
    pub(super) start_page_shown: bool,
    pub(super) recent_click: Option<(PathBuf, std::time::Instant)>,
    /// Persistent focus handle for the status-bar update control so keyboard
    /// focus is preserved across idle/checking/available/ready swaps.
    update_status_focus: FocusHandle,
    /// Cached shaped widths for the two toolbar task triggers ("Annotate", "Scan & OCR").
    /// Owner: `Controls`; limit: 1 entry (24 bytes), keyed by `(language, scale, display_scale)`
    /// and cleared by `Controls::clear_caches` on Free Memory.
    pub(super) task_label_widths: std::cell::Cell<Option<TaskLabelWidths>>,
    /// The document whose XFA notice the reader closed: it is told once per open.
    pub(super) xfa_dismissed: Option<PathBuf>,
    /// The open document showing the form-field notice.
    pub(super) form_notice: Option<u64>,
    #[cfg(test)]
    pub(super) submitted_print_queue: Option<Option<String>>,
}

#[derive(Clone, Copy)]
pub(super) struct TaskLabelWidths {
    pub(super) language: usize,
    pub(super) scale_bits: u32,
    pub(super) scale_factor_bits: u32,
    pub(super) widths: [f32; 2],
}

#[derive(Default)]
struct Parked {
    optimize: Option<Dialog>,
    pdf: Option<(u64, u64, Dialog)>,
}
impl Controls {
    /// Whether a close-confirmation dialog (which displays active job progress) is open.
    pub(super) fn confirming_close(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.panel, Panel::ConfirmClose { .. }))
    }

    /// After a copy of the words under a mark: a warning if words may be missing, else none.
    pub(super) fn say_marked_words_copied(&mut self, partial: bool) {
        self.copy_notice =
            partial.then_some((NoticeText::Key("annotations.partlyReadMarks"), None));
    }

    pub(super) fn review_copy_notice(&mut self, incomplete_page: Option<u32>) {
        self.copy_notice = incomplete_page.map(|page| {
            let mut problems = crate::selection::copy::ProblemPages::default();
            problems.add(page as usize);
            (
                NoticeText::CopyPages("errors.copy.partial", problems, 1),
                None,
            )
        });
    }

    #[cfg(test)]
    pub(super) fn copy_notice_key(&self) -> Option<&'static str> {
        self.copy_notice.as_ref().map(|(notice, _)| notice.key())
    }

    #[cfg(test)]
    pub(super) fn recent_query(&self, cx: &App) -> String {
        let (search, _) = self.recent_search.as_ref().unwrap();
        search.read(cx).text(cx).to_owned()
    }

    pub(super) fn new(cx: &mut Context<Viewer>) -> Self {
        Self {
            dialog: None,
            parked: Parked::default(),
            toolbar_focus: cx.focus_handle(),
            toolbar_focused: None,
            page_editor: None,
            label_width: Default::default(),
            page_button_focus: cx.focus_handle().tab_stop(true),
            zoom_popover: None,
            zoom_button_focus: cx.focus_handle().tab_stop(true),
            menu: None,
            menu_closed: None,
            menu_focus: None,
            menu_trigger: None,
            menu_stale: false,
            app_menu_at: None,
            picker: false,
            error: None,
            copy_notice: None,
            copy_task: None,
            closing: None,
            after_ocr: None,
            settings_page: None,
            shown_update: None,
            combine_page: None,
            task_manager_page: None,
            equalize_notice: None,
            undo_notice: None,
            recent_search: None,
            recent_scroll: gpui::ScrollHandle::new(),
            start_page_shown: false,
            recent_click: None,
            update_status_focus: cx.focus_handle(),
            task_label_widths: std::cell::Cell::new(None),
            xfa_dismissed: None,
            form_notice: None,
            #[cfg(test)]
            submitted_print_queue: None,
        }
    }

    pub(super) fn page_editor_field(&self) -> Option<&Entity<Field>> {
        self.page_editor.as_ref().map(|editor| &editor.field)
    }

    pub(super) fn zoom_popover_field(&self) -> Option<&Entity<Field>> {
        self.zoom_popover.as_ref().map(|popover| &popover.field)
    }

    pub(super) fn menu_stale(&self) -> bool {
        self.menu_stale
    }

    /// Clears rebuildable toolbar layout caches (called on Free Memory).
    pub(super) fn clear_caches(&mut self) {
        self.task_label_widths.set(None);
    }
    /// A file picker of this view is open (M18's insert and extract pickers).
    pub(super) fn set_picker(&mut self, open: bool) {
        self.picker = open;
    }

    pub(super) fn picking(&self) -> bool {
        self.picker
    }

    /// The question whether to keep the changes is open, or its answer is being carried out.
    pub(super) fn deciding_close(&self) -> Option<Scope> {
        if let Some((scope, _)) = &self.closing {
            return Some(*scope);
        }
        match self.dialog.as_ref()?.panel {
            Panel::ConfirmClose { scope, .. } => Some(scope),
            _ => None,
        }
    }

    /// The kind of the open dialog, as the diagnostic log names it (M23).
    pub(super) fn dialog_kind(&self) -> Option<&'static str> {
        Some(match &self.dialog.as_ref()?.panel {
            Panel::Ocr(_) => "ocr",
            Panel::Crop(_) => "crop",
            Panel::Extract(_) => "extract",
            Panel::Equalize(_) => "equalize",
            Panel::Output(_) => "output",
            Panel::Unprotected(_) => "unprotected",
            Panel::Optimize(_) => "optimize",
            Panel::MoreTools(_) => "more-tools",
            Panel::SaveLog(_) => "save-log",
            Panel::ConfirmClose { .. } => "confirm-close",
            Panel::AgentSave(_) => "assistant-save",
            Panel::StopOcr(_) => "stop-ocr",
            _ => "other",
        })
    }

    pub(super) fn entering_page(&self) -> bool {
        // Typed text belongs to the inline page/zoom field, dialog field, or settings page.
        self.page_editor.is_some()
            || self.zoom_popover.is_some()
            || self.settings_page.is_some()
            || matches!(
                self.dialog.as_ref().map(|d| &d.panel),
                Some(Panel::Ocr(_) | Panel::Output(_) | Panel::MoreTools(_) | Panel::Equalize(_))
            )
    }

    /// The open menu's enabled commands by name, in reading order, for the diagnostic log.
    pub(super) fn choices(&self, cx: &App) -> Vec<&'static str> {
        let Some((menu, _)) = &self.menu else {
            return Vec::new();
        };
        menu.read(cx).values().iter().map(Choice::name).collect()
    }

    /// The open menu's captured value of one command, as a later click delivers it.
    #[cfg(test)]
    pub(super) fn choice(&self, name: &str, cx: &App) -> Option<Choice> {
        let (menu, _) = self.menu.as_ref()?;
        menu.read(cx)
            .values()
            .iter()
            .find(|c| c.name() == name)
            .cloned()
    }

    pub(super) fn menu_open(&self, cx: &App) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|(menu, _)| menu.read(cx).is_open())
    }

    pub(super) fn menu_search_focused(&self, window: &Window, cx: &App) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|(menu, _)| menu.read(cx).search_focused(window, cx))
    }

    pub(super) fn mark_menu_stale(&mut self) {
        self.menu_stale = true;
    }

    pub(super) fn take_menu_stale(&mut self) -> bool {
        std::mem::take(&mut self.menu_stale)
    }

    pub(super) fn dismiss_start_after_open(&mut self) {
        if self.start_page_shown {
            self.start_page_shown = false;
            self.recent_search = None;
            self.recent_scroll = gpui::ScrollHandle::new();
        }
    }

    /// The open menu's layer, above the view.
    pub(super) fn menu_layer(&self, cx: &App) -> Option<gpui::AnyElement> {
        ui::menu_layer(&self.menu.as_ref()?.0, cx)
    }

    /// The open menu's row for `action`, as a click on it would choose it.
    #[cfg(test)]
    pub(super) fn menu_choice(&self, action: Action, cx: &App) -> Option<Choice> {
        self.menu_choice_matching(
            |choice| matches!(choice, Choice::Command { action: a, .. } if *a == action),
            cx,
        )
    }

    /// The first open menu row matching `predicate`, as a click on it would choose it.
    pub(super) fn menu_choice_matching(
        &self,
        predicate: impl Fn(&Choice) -> bool,
        cx: &App,
    ) -> Option<Choice> {
        let (menu, _) = self.menu.as_ref()?;
        menu.read(cx)
            .values()
            .iter()
            .find(|choice| predicate(choice))
            .cloned()
    }
}

impl Choice {
    fn name(&self) -> &'static str {
        match self {
            Self::Command { action, .. } => action.descriptor().0,
            Self::Dispatch(action) => action.0.name(),
            Self::Row(_) => "row",
            Self::Canvas(choice) => choice.name(),
            Self::Bookmark(_, choice) => choice.name(),
            Self::SelectAllPages => "select-all-pages",
            Self::InvertPageSelection => "invert-page-selection",
            Self::ToggleKeepToolActive => "annotation-keep-active",
            Self::TakeOut(form) => form.name(),
            Self::SplitView => "split-view",
        }
    }
}

/// The page of a tab without a document, for a move to another window.
pub struct ToolPage(Tool);

enum Tool {
    Combine(Box<combine::CombinePage>),
    Settings,
    TaskManager,
}

/// Higher priority blockers supply the reason shown across all windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RestartState {
    Ready,
    Reopening,
    Busy,
    Combine,
    Assistant,
}

impl Viewer {
    pub(crate) fn restart_state(&self, cx: &App) -> RestartState {
        if crate::assistant::panel::has_unsent(&self.tab.id, self, cx) {
            return RestartState::Assistant;
        }
        if self.combine_busy()
            || self
                .controls
                .combine_page
                .as_ref()
                .is_some_and(combine::CombinePage::has_files)
        {
            return RestartState::Combine;
        }
        let busy = (!self.reopening() && matches!(self.status, Status::Opening))
            || self.controls.picker
            || self.controls.closing.is_some()
            || self.editor.busy()
            || self.has_unsaved_note(cx)
            || self.is_changing()
            || self.exporting()
            || self.converting()
            || self.optimize_job().is_some()
            || matches!(self.capture, super::capture::Capture::Copying)
            || self.review_applying(cx)
            || (self
                .controls
                .dialog
                .as_ref()
                .is_some_and(|dialog| !matches!(dialog.panel, Panel::Updates { .. }))
                && !self.waiting_for_password())
            || self.owner().is_some_and(|shared| {
                let doc = shared.read(cx);
                doc.saving
                    || doc.paging
                    || doc.correcting
                    || doc.ocr.active()
                    || doc.scan.detecting.is_some()
                    || doc.scan.run.is_some()
            })
            || crate::assistant::runtime::working(&self.tab.id, self, cx);
        if busy {
            RestartState::Busy
        } else if self.reopening() {
            RestartState::Reopening
        } else {
            RestartState::Ready
        }
    }

    pub(crate) fn can_restart(&self, cx: &App) -> bool {
        self.restart_state(cx) == RestartState::Ready
    }

    /// The reader works elsewhere while this view asks about a close, or saves for it. The close ends as if they had chosen Cancel. A Save already running finishes.
    pub(crate) fn call_off_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((scope, _)) = self.controls.closing.take() {
            cx.emit(super::TabEvent::Cancelled(scope));
            return;
        }
        let focused = window.focused(cx);
        self.dismiss(window, cx);
        // The keyboard stays where the reader put it. If that was in the question, the window finds
        // the focus lost and gives it back to the shown tab.
        if let Some(focused) = focused {
            window.focus(&focused, cx);
        }
    }

    /// Whether a document-changing gesture is currently under way in this view
    /// that update preservation must wait for.
    pub(crate) fn is_changing(&self) -> bool {
        self.editor.annotation_button().is_some()
            || self.scan_dragging()
            || self.rail.dropping_slot().is_some()
            || self
                .tab
                .sidebar
                .as_ref()
                .is_some_and(|sidebar| sidebar.outline.is_dragging())
    }

    pub(crate) fn cancel_rail_drag(&mut self) {
        self.rail.cancel_drag();
    }

    /// Dismisses an update-restart confirmation dialog when the restart is
    /// cancelled externally (for example, by a new file activation or Cancel).
    pub(crate) fn dismiss_update_restart_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.controls.dialog.as_ref().map(|d| &d.panel),
            Some(Panel::ConfirmClose {
                scope: Scope::UpdateRestart,
                ..
            })
        ) && let Some(dialog) = self.controls.dialog.take()
        {
            window.focus(&dialog.previous, cx);
            cx.notify();
        }
    }

    pub(crate) fn dialog_kind(&self) -> Option<&'static str> {
        self.controls.dialog_kind()
    }

    #[cfg(test)]
    pub(crate) fn set_editor_busy_for_test(&mut self, busy: bool) {
        self.editor.set_busy_for_test(busy);
    }

    pub(crate) fn vacant(&self) -> bool {
        self.document.is_none()
            && !self.is_cold()
            && self.shared().is_none()
            && self.silent().is_none()
            && !self.controls.picker
            && self.controls.dialog.is_none()
            && !self.is_tool_page()
    }

    /// Whether the tab shows Settings, Combine or the Task Manager.
    pub(crate) fn is_tool_page(&self) -> bool {
        self.is_settings_page() || self.is_combine_page() || self.is_task_manager_page()
    }

    /// The page a moved tab opens again in its new window.
    pub(super) fn tool_page(&self) -> Option<ToolPage> {
        let page = if let Some(page) = &self.controls.combine_page {
            Tool::Combine(Box::new(page.moved()))
        } else if self.is_settings_page() {
            Tool::Settings
        } else if self.is_task_manager_page() {
            Tool::TaskManager
        } else {
            return None;
        };
        Some(ToolPage(page))
    }

    pub(super) fn open_tool_page(
        &mut self,
        page: ToolPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match page.0 {
            Tool::Combine(page) => {
                // Reads already in flight answer the old viewer.
                self.read_combine_sizes(page.pending_sizes(), 0, cx);
                self.controls.combine_page = Some(*page);
                self.open_combine_page(window, cx);
            }
            Tool::Settings => self.open_settings_page(window, cx),
            Tool::TaskManager => self.open_task_manager_page(window, cx),
        }
    }

    pub(crate) fn can_reuse_for_open(&self) -> bool {
        self.vacant() && !matches!(self.status, Status::Opening)
    }

    pub(super) fn record_undo_notice(
        &mut self,
        content: u64,
        pages: Option<(&'static str, usize)>,
    ) {
        self.controls.undo_notice = Some(UndoNotice {
            seq: UNDO_NOTICE_SEQ.fetch_add(1, Ordering::Relaxed),
            content,
            pages,
        });
    }

    pub(crate) fn accept(&mut self, opened: Opened, cx: &mut Context<Self>) {
        self.controls.error = None;
        self.controls.copy_notice = None;
        self.controls.copy_task = None;
        self.controls.undo_notice = None;
        self.controls.settings_page = None;
        self.controls.combine_page = None;
        self.controls.task_manager_page = None;
        if !self.controls.start_page_shown {
            self.controls.recent_search = None;
            self.controls.recent_scroll = gpui::ScrollHandle::new();
        }
        self.defaults(cx);
        self.scroll = Default::default();
        self.rotation = 0;
        self.entry.clear();
        self.next_document += 1;
        self.options.file = Some(opened.path.clone());
        self.opened(self.next_document, Ok(opened), cx);
    }

    fn finish_copy(
        &mut self,
        mut outcome: crate::selection::copy::CopyOutcome,
        labels: Option<&crate::page_labels::PageLabels>,
        cx: &mut Context<Self>,
    ) {
        let copied = !outcome.text.is_empty()
            && (outcome.problems.count == 0 || outcome.text_pages.is_some());
        if copied {
            if !outcome.truncated
                && let (Some(labels), Some((first, last))) = (labels, outcome.text_pages)
            {
                let printed = |page| labels.label(page).unwrap_or_else(|| page.to_string());
                let strings = &cx.global::<Settings>().active.strings;
                let citation = if first == last {
                    strings
                        .text("contextMenu.citedPage")
                        .replace("{page}", &printed(first))
                } else {
                    strings
                        .text("contextMenu.citedPages")
                        .replace("{first}", &printed(first))
                        .replace("{last}", &printed(last))
                };
                outcome.text.push(' ');
                outcome.text.push_str(&citation);
            }
            cx.write_to_clipboard(ClipboardItem::new_string(outcome.text));
        }
        let notice = if outcome.truncated {
            Some(NoticeText::Key("errors.copy.truncated"))
        } else if outcome.problems.count > 0 {
            let key = if !copied {
                "errors.copy.unreadable"
            } else if outcome.total_pages > 1 {
                "errors.copy.partialTotal"
            } else {
                "errors.copy.partial"
            };
            Some(NoticeText::CopyPages(
                key,
                outcome.problems,
                outcome.total_pages,
            ))
        } else {
            None
        };
        self.controls.copy_notice = notice.map(|notice| (notice, None));
        cx.notify();
    }

    pub(super) fn copy_selection(&mut self, form: CopyForm, cx: &mut Context<Self>) {
        use crate::selection::{
            copy::{TextSource, collapse_paragraphs as collapse, copy_file},
            layer::CopyPlan,
        };
        let Some(document) = &self.document else {
            return;
        };
        let collapse_paragraphs = form != CopyForm::Lines;
        let labels = (form == CopyForm::WithPage).then(|| document.labels.clone());
        self.controls.copy_notice = None;
        self.controls.copy_task = None;
        match document.text.copy_plan() {
            CopyPlan::Empty => {}
            CopyPlan::Immediate(mut outcome) => {
                if collapse_paragraphs {
                    outcome.text = collapse(&outcome.text);
                }
                self.finish_copy(outcome, labels.as_ref(), cx);
            }
            CopyPlan::Portioned(request) => {
                let (grant, revision) = (document.grant.clone(), document.revision.to_string());
                let source = match &document.source {
                    Source::Pdf(_) => self.shared().map(|_| TextSource::pdf(grant, revision)),
                    Source::Djvu(view) => {
                        Some(TextSource::djvu(grant, revision, view.components.clone()))
                    }
                };
                let Some(source) = source else {
                    self.controls.copy_notice =
                        Some((NoticeText::Key("errors.copy.notLoaded"), None));
                    cx.notify();
                    return;
                };
                let document_id = document.id;
                let place = document.grant.path.clone();
                let generation = self.shown_generation();
                self.controls.copy_task = Some(cx.spawn(async move |this, cx| {
                    let result = files::run(place, cx.background_executor(), move || {
                        copy_file(source, &request, collapse_paragraphs)
                    })
                    .await;
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.controls.copy_task = None;
                        if viewer.document.as_ref().map(|document| document.id) != Some(document_id)
                            || viewer
                                .shared()
                                .is_none_or(|shared| shared.read(cx).generation != generation)
                        {
                            return;
                        }
                        match result {
                            Ok(outcome) => viewer.finish_copy(outcome, labels.as_ref(), cx),
                            Err(error) => {
                                crate::app_log::error(&format!("copy failed: {error}"));
                                viewer.controls.copy_notice =
                                    Some((NoticeText::Key("errors.copy.failed"), Some(error)));
                            }
                        }
                        cx.notify();
                    });
                }));
            }
        }
    }

    pub(crate) fn open_error(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.open_error_with_reason(key, path, None, cx);
    }

    pub(crate) fn open_error_with_reason(
        &mut self,
        key: &'static str,
        path: Option<PathBuf>,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = &reason {
            crate::app_log::error(&format!("viewer error ({key}): {reason}"));
        }
        self.controls.error = Some((key, path, reason));
        self.controls.recent_click = None;
        self.record(json!({"event":"open-failed","error":key}));
        cx.notify();
    }

    pub(super) fn defaults(&mut self, cx: &App) {
        let active = &cx.global::<Settings>().active;
        self.continuous = active.continuous;
        self.view_mode = match active.default_view_mode {
            crate::shell::settings::ViewMode::Single => crate::layout::ViewMode::Single,
            crate::shell::settings::ViewMode::Facing => crate::layout::ViewMode::Facing,
            crate::shell::settings::ViewMode::FacingFirstSingle => {
                crate::layout::ViewMode::FacingFirstSingle
            }
        };
        self.right_to_left = None;
        self.equalize_widths = active.equalize_page_widths;
        self.zoom = match ZOOMS[active.zoom] {
            "fit-height" => Zoom::FitHeight,
            "100" => Zoom::Manual(1.0),
            "125" => Zoom::Manual(1.25),
            "150" => Zoom::Manual(1.5),
            _ => Zoom::FitWidth,
        };
    }

    pub(super) fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.controls.error.is_none() && self.retained_output() {
            cx.emit(super::TabEvent::CloseRequested);
            return;
        }
        self.controls.error = None;
        let _ = self.take_failed_zoom(Some(super::FailedZoomReason::Watchdog));
        if matches!(self.status, Status::Failed(_)) && !self.retained_output() {
            self.status = Status::Empty;
        }
        cx.notify();
    }

    pub(crate) fn accepts_input(&self) -> bool {
        !self.editor.busy()
            && !self.controls.picker
            && self.controls.dialog.is_none()
            && !self.converting()
    }

    pub(super) fn saved_path<'a>(&'a self, cx: &'a App) -> Option<&'a std::path::Path> {
        match self.shared() {
            Some(shared) => shared.read(cx).saved_path(),
            None => Some(&self.document.as_ref()?.grant.path),
        }
    }

    /// Running work that may show: a Save or a text-label commit. A system file
    /// dialog is not work, so nothing behind it changes its look; `accepts_input`
    /// and `focus_state` still refuse commands meanwhile.
    pub(super) fn raw_busy_or_saving(&self, cx: &App) -> bool {
        (self.editor.busy() && !self.editor.picking())
            || self.shared().is_some_and(|shared| shared.read(cx).saving)
    }

    /// True only once `busy` or `saving` has lasted at least 300 ms (`LOADING_REVEAL_DELAY`),
    /// so short saves and label commits never blink grey buttons, spinners, or status text.
    pub(super) fn visual_busy_shown(&self, cx: &App) -> bool {
        self.raw_busy_or_saving(cx) && self.busy_loading.is_shown()
    }

    /// Painted chrome focus state: hides transient `busy` / `saving` states for the
    /// first 300 ms and omits `modal` so opening a dialog never greys out toolbar,
    /// status bar, or sidebar chrome behind the modal scrim, while `focus_state`
    /// still refuses commands immediately.
    pub(super) fn visual_focus_state(&self, window: &Window, cx: &App) -> Focus {
        let mut focus = self.focus_state(window, cx);
        if !self.visual_busy_shown(cx) {
            focus.saving = false;
            focus.busy = false;
        }
        focus.modal = false;
        focus
    }

    fn modal_open(&self, cx: &App) -> bool {
        self.controls.dialog.is_some()
            || self.converting()
            || self
                .controls
                .settings_page
                .as_ref()
                .is_some_and(|page| page.provider_modal_open(cx))
    }

    pub(super) fn blocked_zoom_step(&self, page: usize) -> Option<Action> {
        let scale = self.scale_for_target(page, self.viewport);
        if step_zoom(scale, -1) == scale {
            Some(Action::ZoomOut)
        } else if step_zoom(scale, 1) == scale {
            Some(Action::Reader(Command::Zoom))
        } else {
            None
        }
    }

    pub(super) fn focus_state(&self, window: &Window, cx: &App) -> Focus {
        // Until an open over Start commits, menus and shortcuts see Start.
        let kept = self.keeping_start_while_opening(cx);
        let document = self.document.as_ref().filter(|_| !kept);
        let edits = document.and_then(|doc| doc.edits.as_ref());
        let (previous, next) = self.view_mode.turn_targets(self.page, self.pages().len());
        Focus {
            document: document.map(|doc| doc.id),
            pdf: document.is_some_and(|doc| matches!(doc.source, Source::Pdf(_))),
            whiteboard: document.is_some() && self.is_whiteboard(cx),
            editable: !kept && self.editable(),
            can_annotate: !kept && self.can_annotate(),
            has_selection: document.is_some_and(|doc| doc.text.has_selection()),
            can_step_match: self.can_step_match(cx),
            has_path: !kept && self.saved_path(cx).is_some(),
            annotation: self.editor.selected().is_some(),
            tool: self.tool_in_hand(cx).map(super::editor::Tool::action),
            dirty: self.unsaved(cx),
            // Undo applies a picture being placed, then takes it back.
            undo: self.editor.image.is_some() || edits.is_some_and(PilotEdit::can_undo),
            redo: edits.is_some_and(PilotEdit::can_redo),
            composition: if self.review_typing(window, cx) {
                Some(Composition::Review)
            } else if self
                .editor
                .draft_focus(cx)
                .is_some_and(|focus| focus.is_focused(window))
            {
                Some(Composition::Note)
            } else {
                None
            },
            review: self.review_open(),
            scan: self.scan_open(),
            exporting: self.exporting() || matches!(self.capture, super::capture::Capture::Copying),
            opening: edits.and_then(|edits| edits.metadata().opening.map(|opening| opening.0)),
            here: self.page.saturating_sub(1) as u32,
            labels: edits.is_some_and(|edits| edits.metadata().labels.is_some()),
            busy: self.editor.busy_non_save() || self.controls.picker,
            loading: !kept && matches!(self.status, Status::Opening),
            modal: self.modal_open(cx),
            fullscreen: shell::fullscreen(window),
            continuous: self.continuous,
            blocked_zoom_step: document.and_then(|_| self.blocked_zoom_step(self.page)),
            actual_size: matches!(self.zoom, Zoom::Manual(scale) if (scale - 1.0).abs() < 0.0001),
            fit_width: self.zoom == Zoom::FitWidth,
            fit_height: self.zoom == Zoom::FitHeight,
            equalize_widths: self.equalize_widths,
            view_mode: self.view_mode,
            right_to_left: self.view_mode != crate::layout::ViewMode::Single
                && self.right_to_left(),
            hand: self.hand,
            facing: self.view_mode != crate::layout::ViewMode::Single,
            has_previous_page: previous.is_some(),
            has_next_page: next.is_some(),
            zoom_area: self.area_armed,
            tabs: self.tab.context.tabs,
            can_reopen_closed_tab: crate::workspace::session::has_closed_tabs(cx),
            other_windows: crate::workspace::session::workspaces(cx)
                .into_iter()
                .filter(|other| other.window_id() != window.window_handle().window_id())
                .count(),
            can_split: self.tab.context.can_split,
            can_maximize_pane: self.tab.context.can_maximize_pane,
            pane_maximized: self.tab.context.pane_maximized,
            assistant_enabled: crate::assistant::runtime::enabled(cx),
            assistant_open: crate::assistant::panel::is_open(&self.tab.id, self, cx),
            pen_tablet_mode: cx.global::<Settings>().active.pen_tablet_mode,
            moving: self.tab.context.moving,
            back: self.can_navigate(crate::workspace::navigation::Step::Back, cx),
            forward: self.can_navigate(crate::workspace::navigation::Step::Forward, cx),
            sidebar: self.tab.sidebar.as_ref().is_some_and(|s| s.open),
            annotations_open: self
                .tab
                .sidebar
                .as_ref()
                .is_some_and(|s| s.open && s.panel == super::tab::Panel::Annotations),
            saving: self.shared().is_some_and(|shared| shared.read(cx).saving),
            save_failed: self
                .shared()
                .is_some_and(|shared| shared.read(cx).save_failed()),
            exporting_docx: self.exporting_docx(),
            target_pages: self.rail.selection.pages.len(),
            total_pages: self.pages().len(),
        }
    }

    pub(crate) fn menu_focus(&self, window: &Window, cx: &App) -> (Focus, bool, bool) {
        let mut focus = self.visual_focus_state(window, cx);
        focus.modal = self.modal_open(cx);
        let (scan_undo, scan_redo) = if self.scan_focused(window) {
            self.scan_history_available(cx)
        } else {
            (false, false)
        };
        (focus, scan_undo, scan_redo)
    }

    #[cfg(test)]
    pub(crate) fn force_busy_elapsed_for_test(&mut self, elapsed: std::time::Duration) {
        self.busy_loading.force_elapsed_for_test(elapsed);
    }

    /// Whether the file has a whiteboard's name and place: its tools and controls follow that.
    pub(super) fn is_whiteboard(&self, cx: &App) -> bool {
        if let Some(shared) = self.shared() {
            return crate::whiteboard::is_whiteboard_path(&shared.read(cx).destination());
        }
        self.document
            .as_ref()
            .is_some_and(|doc| crate::whiteboard::is_whiteboard_path(&doc.grant.path))
    }

    /// Asked at each close, so a Save As decides it anew.
    fn is_managed_board(&self, cx: &App) -> bool {
        self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            crate::whiteboard::is_managed(&shared.destination(), &session::whiteboard_root(cx))
        })
    }

    /// Whether this view may close now. `survives`: another view keeps its document. Otherwise unsaved
    /// work asks first, and the answer comes back as a `TabEvent`.
    pub fn may_close(
        &mut self,
        scope: Scope,
        survives: bool,
        answers: &Confirmations,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Decision {
        self.commit_inline_editors(window, cx);
        let leaves_save = scope == Scope::Quit && self.save_hangs(cx);
        if leaves_save {
            // An earlier close waits for this Save.
            self.controls.closing = None;
        } else if self
            .controls
            .closing
            .as_ref()
            .is_some_and(|(pending, _)| *pending == scope)
        {
            return Decision::Prompted;
        }
        let blocked = if scope == Scope::UpdateRestart {
            !self.can_restart(cx) || cx.global::<Settings>().saving
        } else {
            !update::accepting(cx)
                || (if leaves_save {
                    self.editor.busy_non_save()
                } else {
                    self.editor.busy()
                })
                || self.controls.picker
                || self.converting()
                || self.dialog_holds_close(cx)
                || (self.review_applying(cx)
                    && self
                        .shared()
                        .is_none_or(|s| !s.read(cx).correction_queued()))
                || cx.global::<Settings>().saving
                || self.shared().is_some_and(|shared| {
                    let doc = shared.read(cx);
                    !survives
                        && (doc.saving && !leaves_save
                            || (doc.paging && !doc.paging_queued())
                            || (doc.correcting && !doc.correction_queued())
                            || doc.ocr.applying())
                })
        };
        if blocked || !self.finish_image(true, cx) {
            return Decision::Blocked;
        }
        if scope != Scope::UpdateRestart && (scope == Scope::Tab || !self.waiting_for_password()) {
            // Keep a password prompt while another tab can still cancel the window close.
            self.dismiss(window, cx);
        }
        let changes = Changes {
            review: self.shared().filter(|_| !survives).and_then(|shared| {
                let document = shared.read(cx);
                let generation = document.review.pending()?;
                (scope != Scope::UpdateRestart || !document.unsaved_work_proven())
                    .then_some((document.key, generation))
            }),
            scan: self.shared().filter(|_| !survives).and_then(|shared| {
                let document = shared.read(cx);
                document
                    .scan
                    .not_stored
                    .map(|_| (document.key, document.scan.prefs_dirty))
            }),
            document: self.shared().and_then(|shared| {
                let shared = shared.read(cx);
                let edits = shared.edits.as_ref()?;
                // The next start brings back what was read back from the disk, still unsaved.
                let kept = scope == Scope::UpdateRestart && shared.unsaved_work_proven();
                (!survives && !kept && !leaves_save && edits.dirty() && !shared.leaves_waiting())
                    .then_some((shared.key, edits.generation()))
            }),
            notes: self
                .unsaved_notes(cx)
                .into_iter()
                .filter(|_| !leaves_save)
                .map(|n| (self.tab.id.clone(), n))
                .collect(),
            jobs: self
                .running_jobs(survives, cx)
                .into_iter()
                .map(|(job, _)| job)
                .chain(session::stopped_extractions(scope, cx))
                .collect(),
        };
        if answers.covers(&changes) {
            if scope != Scope::UpdateRestart
                && let Some(shared) = self.shared().cloned()
                && (!survives || self.review_applying(cx))
            {
                let blocked = shared.update(cx, |d, cx| {
                    d.cancel_correction(cx);
                    if !survives {
                        d.cancel_paging(cx);
                    }
                    d.correcting || (!survives && d.paging)
                });
                if blocked {
                    return Decision::Blocked;
                }
            }
            return Decision::Ready;
        }
        // ED-34 (C9), R02.3, A36.01: a whiteboard the app manages saves on close without prompting.
        // Keep the caller's pending close state (`Session.quitting`,
        // `Session.closing`, `Session.restarting`) alive while the save runs, so
        // `settle_close` finishes the close or cancels cleanly. If `save_guarded`
        // refused synchronously, `controls.closing` is already cleared -> `Blocked`.
        let unresolved = self
            .shared()
            .is_some_and(|shared| shared.read(cx).unresolved_copy);
        if !unresolved
            && self.is_managed_board(cx)
            && (changes.document.is_some() || !changes.notes.is_empty())
            && changes.review.is_none()
            && changes.scan.is_none()
            && changes.jobs.is_empty()
        {
            self.save_and_close(scope, changes, protected::Saving::Save, window, cx);
            return if self.controls.closing.is_some() {
                Decision::Prompted
            } else {
                Decision::Blocked
            };
        }
        self.show_panel(
            Panel::ConfirmClose {
                save: if unresolved {
                    CloseSave::Copy {
                        original: self.file(cx),
                    }
                } else {
                    CloseSave::Current
                },
                target: self.next_document,
                scope,
                changes,
            },
            window,
            cx,
        );
        Decision::Prompted
    }

    /// Whether the document's Save has waited so long for its drive that a Quit leaves it behind.
    pub(crate) fn save_hangs(&self, cx: &App) -> bool {
        self.shared()
            .is_some_and(|shared| shared.read(cx).save_hangs())
    }

    /// The long jobs that closing this view would stop, and the pages each has done of how many
    /// once it counts them. A document's own jobs go on while another view `survives`.
    pub(super) fn running_jobs(&self, survives: bool, cx: &App) -> Vec<(Job, Option<(u32, u32)>)> {
        let document = self
            .shared()
            .filter(|_| !survives)
            .map(|shared| shared.read(cx).running_jobs());
        document
            .into_iter()
            .flatten()
            .chain(self.export_job())
            .chain(self.optimize_job().map(|job| (job, None)))
            .chain(self.combine_job().map(|job| (job, None)))
            .collect()
    }

    /// Whether the open dialog keeps its view open: it has work running, or it is itself the
    /// question of another close. Any other dialog closes with its view.
    fn dialog_holds_close(&self, cx: &App) -> bool {
        let Some(dialog) = &self.controls.dialog else {
            return false;
        };
        self.controls.closing.is_some()
            || match &dialog.panel {
                Panel::ConfirmClose { .. } => true,
                Panel::Updates { .. } => update::held(cx),
                Panel::Equalize(equalize) => equalize.is_running(),
                Panel::Optimize(optimize) => optimize.working(),
                Panel::Password(password) => password.checking,
                // A run goes on without its dialog, and the question of the close names it.
                Panel::Ocr(_)
                | Panel::ClearRecent
                | Panel::Crop(_)
                | Panel::Extract(_)
                | Panel::Output(_)
                | Panel::PrintConfirm { .. }
                | Panel::Unprotected(_)
                | Panel::AgentSave(_)
                | Panel::StopOcr(_)
                | Panel::MoreTools(_)
                | Panel::SaveLog(_) => false,
            }
    }

    /// Whether the open dialog, native picker, or conversion banner visibly explains
    /// why this view cannot close right now.
    pub(crate) fn holds_close_visibly(&self, cx: &App) -> bool {
        self.dialog_holds_close(cx) || self.controls.picker || self.converting()
    }

    /// Whether this view currently blocks closing without opening a new confirmation dialog.
    pub(crate) fn is_close_blocked(&self, scope: Scope, survives: bool, cx: &App) -> bool {
        if self
            .controls
            .closing
            .as_ref()
            .is_some_and(|(pending, _)| *pending == scope)
        {
            return false;
        }
        if scope == Scope::UpdateRestart {
            !self.can_restart(cx) || cx.global::<Settings>().saving
        } else {
            !update::accepting(cx)
                || self.editor.busy()
                || self.controls.picker
                || self.converting()
                || self.controls.closing.is_some()
                || self.dialog_holds_close(cx)
                || (self.review_applying(cx)
                    && self
                        .shared()
                        .is_none_or(|s| !s.read(cx).correction_queued()))
                || cx.global::<Settings>().saving
                || self.shared().is_some_and(|shared| {
                    let doc = shared.read(cx);
                    !survives
                        && (doc.saving
                            || (doc.paging && !doc.paging_queued())
                            || (doc.correcting && !doc.correction_queued())
                            || doc.ocr.applying())
                })
        }
    }

    /// The keyboard focus handle of any open modal dialog, so restoring focus to an
    /// active tab keeps keyboard input inside `ConfirmClose` or another active dialog.
    pub(in crate::viewport) fn dialog_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        let dialog = self.controls.dialog.as_ref()?;
        match &dialog.panel {
            Panel::Password(_) => self.password_focus(cx),
            Panel::Ocr(ocr) => Some(ocr.focus(cx).unwrap_or_else(|| dialog.focus.clone())),
            _ => Some(dialog.focus.clone()),
        }
    }

    pub(super) fn confirm_print(
        &mut self,
        prepared: crate::output::Prepared,
        queues: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_panel(
            Panel::PrintConfirm {
                prepared: Box::new(prepared),
                queues,
                chosen: 0,
                footer_selected: None,
            },
            window,
            cx,
        );
    }

    pub(super) fn select_print_queue(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel:
                Panel::PrintConfirm {
                    queues,
                    chosen,
                    footer_selected,
                    ..
                },
            ..
        }) = &mut self.controls.dialog
            && index < queues.len()
        {
            *chosen = index;
            *footer_selected = None;
            cx.notify();
        }
    }

    pub(super) fn submit_print_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.controls.dialog.as_ref().map(|d| &d.panel),
            Some(Panel::PrintConfirm { .. })
        ) && let Some(Dialog {
            panel:
                Panel::PrintConfirm {
                    prepared,
                    queues,
                    chosen,
                    ..
                },
            ..
        }) = self.controls.dialog.take()
        {
            crate::workspace::window::focus_after_question(self, window, cx);
            let queue = queues.get(chosen).cloned();
            #[cfg(test)]
            {
                self.controls.submitted_print_queue = Some(queue.clone());
            }
            self.deliver_print(*prepared, queue, window, cx);
            cx.notify();
        }
    }

    pub(super) fn perform_updates_action(
        &mut self,
        action: update::DialogAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            update::DialogAction::Close => self.dismiss(window, cx),
            update::DialogAction::Details => update::toggle_details(cx),
            update::DialogAction::Command(update::Command::Cancel) if update::held(cx) => {
                // Cancel a held restart just like Escape, returning focus to
                // the editor whose work prevented the restart.
                self.dismiss(window, cx);
            }
            update::DialogAction::Command(command) => {
                if matches!(
                    command,
                    update::Command::Defer
                        | update::Command::Download
                        | update::Command::DownloadForMe
                        | update::Command::DownloadForAdministrator
                        | update::Command::DownloadPage
                        | update::Command::Install
                ) {
                    // Dismiss on `self` before calling `update::perform`, because
                    // `session::close_updates_dialog` cannot re-entrantly borrow
                    // this view/window while its event handler is running.
                    self.dismiss(window, cx);
                }
                update::perform(command, cx);
                cx.notify();
            }
        }
    }

    /// Shows the window's `rows` as this view's menu at `anchor`, unless a dialog or a running
    /// task owns the view. The window's own list stays separate from this surface (W17).
    pub(crate) fn show_choices(
        &mut self,
        title: String,
        rows: Vec<ChoiceRow>,
        anchor: ui::MenuAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if rows.is_empty() || !self.accepts_input() {
            return false;
        }
        let mut entries = Vec::new();
        let mut section = rows[0].section;
        for (index, row) in rows.into_iter().enumerate() {
            if row.section != section {
                entries.push(ui::MenuEntry::Separator);
                section = row.section;
            }
            entries.push(
                ui::MenuItem::new(Choice::Row(index), row.label)
                    .disabled(row.disabled)
                    .icon(row.icon)
                    .into(),
            );
        }
        self.open_menu(
            title,
            entries,
            anchor,
            ui::menu::MenuLayout::Toolbar(ui::tokens::TAB_CONTEXT_MENU_MIN_WIDTH),
            window,
            cx,
        );
        true
    }

    /// The application menu: Stable's menu bar menus (C4's, `shell::menus`), each a submenu.
    fn app_menu_entries(&self, window: &Window, cx: &App) -> Vec<ui::MenuEntry<Choice>> {
        let strings = cx.global::<Settings>().active.strings.clone();
        let label = |key| strings.text(key).to_owned();
        let mut context = crate::workspace::actions::context(cx, label);
        // This view is the one in front; its state is the one the menu shows.
        context.has_window = true;
        context.focus = self.focus_state(window, cx);
        context.text_edit = crate::field::focused_edit_state(window, cx)
            .or_else(|| {
                self.password_can_paste()
                    .then_some(crate::field::EditState {
                        can_cut: false,
                        can_copy: false,
                        can_paste: true,
                    })
            })
            .or(context.text_edit);
        let focus = context.focus;
        shell::menus::build(context, &strings)
            .into_iter()
            .filter(|menu| !menu.items.is_empty())
            .map(|menu| ui::MenuEntry::Submenu {
                label: menu.name,
                icon: None,
                disabled: menu.disabled,
                entries: menu_rows(menu.items, focus.document, &strings),
            })
            .collect()
    }

    /// The application menu from the window menu button, under it (Stable's `WindowMenuButton`).
    pub(crate) fn app_menu_from(
        &mut self,
        button: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let anchor = if button.size.width > gpui::px(0.) && button.size.height > gpui::px(0.) {
            ui::MenuAnchor::Below(button)
        } else {
            ui::MenuAnchor::Point(gpui::point(gpui::px(0.), gpui::px(0.)))
        };
        self.controls.app_menu_at = Some(anchor);
        let target = self.document.as_ref().map(|doc| doc.id);
        self.dispatch(Action::Menu, Origin::Platform, target, window, cx);
        self.controls.app_menu_at = None;
        self.controls.menu_trigger = Some("window-menu");
    }

    /// Whether the open menu belongs to the button `trigger`.
    pub(crate) fn menu_opened_by(&self, trigger: &str, cx: &App) -> bool {
        self.controls.menu_open(cx) && self.controls.menu_trigger == Some(trigger)
    }

    pub(crate) fn menu_open(&self, cx: &App) -> bool {
        self.controls.menu_open(cx)
    }

    fn select_first_menu_row(&mut self, cx: &mut Context<Self>) {
        if let Some((menu, _)) = &self.controls.menu {
            menu.update(cx, |menu, cx| menu.select_first(cx));
        }
    }

    /// Toggles the `≡` application menu from keyboard (`F10` / bare `Alt`),
    /// closing and restoring focus if already open. Marks the first row so
    /// `Right` / `Enter` work immediately without pressing `Down` first.
    pub(crate) fn toggle_app_menu_from(
        &mut self,
        button: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controls.menu_open(cx) {
            self.close_menu(window, cx);
        } else {
            self.app_menu_from(button, window, cx);
            self.select_first_menu_row(cx);
        }
    }

    /// Opens the matching top-level application menu section for `Alt+<letter>`
    /// (e.g. `Alt+F` -> File, `Alt+V` -> View) anchored under `≡`. Returns
    /// `true` if a top-level menu matched.
    pub(crate) fn open_app_menu_section_by_key(
        &mut self,
        letter: char,
        button: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let want = letter.to_lowercase().next();
        let Some(want) = want else {
            return false;
        };
        let entries = self.app_menu_entries(window, cx);
        let strings = &cx.global::<Settings>().active.strings;
        let matched = entries.into_iter().find_map(|entry| match entry {
            ui::MenuEntry::Submenu { label, entries, .. }
                if shell::menus::section_access_key(strings, label.as_ref()) == Some(want) =>
            {
                Some((label.to_string(), entries))
            }
            _ => None,
        });
        let Some((label, section_entries)) = matched else {
            return false;
        };
        let anchor = if button.size.width > gpui::px(0.) && button.size.height > gpui::px(0.) {
            ui::MenuAnchor::Below(button)
        } else {
            ui::MenuAnchor::Point(gpui::point(gpui::px(0.), gpui::px(0.)))
        };
        self.open_menu(
            label,
            section_entries,
            anchor,
            ui::tokens::TOOLBAR_APP_MENU_MIN_WIDTH,
            window,
            cx,
        );
        self.select_first_menu_row(cx);
        true
    }

    #[cfg(test)]
    pub(crate) fn choose_app_menu_label(
        &mut self,
        submenu_label: &str,
        item_label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let entries = self.app_menu_entries(window, cx);
        let found = entries.into_iter().find_map(|entry| match entry {
            ui::MenuEntry::Submenu { label, entries, .. } if label.as_ref() == submenu_label => {
                entries.into_iter().find_map(|row| match row {
                    ui::MenuEntry::Item(item)
                        if !item.disabled && item.label.as_ref() == item_label =>
                    {
                        Some((item.value, item.shortcut.to_string()))
                    }
                    _ => None,
                })
            }
            _ => None,
        });
        // Open the real anchored menu so the menu takes focus, just like clicking the left button.
        self.app_menu_from(gpui::Bounds::default(), window, cx);
        let (choice, shortcut) = found?;
        self.chosen(choice, window, cx);
        self.close_menu(window, cx);
        Some(shortcut)
    }

    #[cfg(test)]
    pub(crate) fn search_field_text(&self, cx: &App) -> Option<String> {
        self.tab
            .sidebar
            .as_ref()?
            .query
            .as_ref()
            .map(|field| field.read(cx).text().to_owned())
    }

    /// Where a menu of the toolbar's Menu button opens: under it, else at the view's top end.
    fn menu_button_anchor(&self, window: &Window) -> ui::MenuAnchor {
        match self.buttons.iter().find(|(id, _)| *id == "menu") {
            Some((_, bounds)) => ui::MenuAnchor::Below(*bounds),
            None => ui::MenuAnchor::Point(gpui::point(window.viewport_size().width, gpui::px(0.))),
        }
    }

    pub(super) fn open_menu(
        &mut self,
        label: String,
        entries: Vec<ui::MenuEntry<Choice>>,
        anchor: ui::MenuAnchor,
        layout: impl Into<ui::menu::MenuLayout>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let menu = self.menu_to_open(&label, &entries, None, window, cx);
        menu.update(cx, |menu, cx| {
            menu.open(label, entries, anchor, layout, window, cx)
        });
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_searchable_menu(
        &mut self,
        label: String,
        entries: Vec<ui::MenuEntry<Choice>>,
        search: ui::MenuSearch<Choice>,
        anchor: ui::MenuAnchor,
        min_width: f32,
        trigger: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = self.menu_to_open(&label, &entries, Some(trigger), window, cx);
        menu.update(cx, |menu, cx| {
            menu.open_searchable(label, entries, search, anchor, min_width, window, cx)
        });
        cx.notify();
    }

    /// The one menu of this view, ready to be filled: open editors are committed and the
    /// focus to give back is remembered.
    fn menu_to_open(
        &mut self,
        label: &str,
        entries: &[ui::MenuEntry<Choice>],
        trigger: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ui::Menu<Choice>> {
        self.commit_inline_editors(window, cx);
        self.controls.menu_stale = false;
        self.controls.menu_trigger = trigger;
        if !self.controls.menu_open(cx) {
            self.controls.menu_focus = window.focused(cx);
        }
        // The menu's commands in reading order, for lanes that walk it with the keyboard.
        let mut values = Vec::new();
        ui::menu::collect(entries, &mut values);
        self.record(json!({"event": "menu", "label": label,
            "commands": values.iter().map(Choice::name).collect::<Vec<_>>()}));
        if let Some((menu, _)) = &self.controls.menu {
            return menu.clone();
        }
        let menu = ui::Menu::new(cx);
        let chosen = cx.subscribe_in(
            &menu,
            window,
            |viewer, _, ui::MenuChosen(choice): &ui::MenuChosen<Choice>, window, cx| {
                viewer.chosen(choice.clone(), window, cx)
            },
        );
        let closed = cx.subscribe(&menu, |_, _, _: &ui::menu::MenuClosed, cx| cx.notify());
        self.controls.menu = Some((menu.clone(), chosen));
        self.controls.menu_closed = Some(closed);
        menu
    }

    pub(super) fn chosen(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        // A style control leaves its menu open, so the focus stays where it is.
        match choice {
            Choice::Bookmark(
                target,
                style @ (BookmarkChoice::ToggleBold
                | BookmarkChoice::ToggleItalic
                | BookmarkChoice::SetColor(_)),
            ) => return self.restyle_from_menu(target, style, window, cx),
            Choice::Canvas(choice @ CanvasChoice::SetAnnotationColor { .. }) => {
                return self.run_canvas_choice(choice, window, cx);
            }
            _ => {}
        }
        let previous = self.controls.menu_focus.take();
        match choice {
            Choice::Command {
                action,
                target,
                pages,
            } => {
                // Find needs to know if the query field had focus before the menu.
                // Other document commands return to the reading surface first.
                if self.document.is_some() && action != Action::Find {
                    window.focus(&self.focus, cx);
                } else if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                self.dispatch_on(action, Origin::Menu, target, pages, window, cx);
            }
            Choice::Dispatch(action) => {
                if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                window.dispatch_action(action.0, cx);
            }
            Choice::SelectAllPages | Choice::InvertPageSelection => {
                if let Some(sidebar) = &self.tab.sidebar {
                    window.focus(&sidebar.focuses.rail, cx);
                }
                let count = self.pages().len();
                if choice == Choice::SelectAllPages {
                    self.rail.selection.select_all(count);
                } else {
                    self.rail.selection.invert(count);
                }
                self.rested = false;
                cx.notify();
            }
            Choice::ToggleKeepToolActive => {
                if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                let next = !cx.global::<Settings>().active.annotation_keep_active;
                self.set_keep_tool_active(next, cx);
            }
            Choice::TakeOut(form) => {
                if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                self.take_out_annotations(form, cx);
            }
            Choice::SplitView => {
                let viewer = cx.entity();
                window.defer(cx, move |_, cx| {
                    viewer.update(cx, |_, cx| cx.emit(super::TabEvent::OpenSplitMenu));
                });
            }
            Choice::Row(index) => cx.emit(super::TabEvent::Chosen(index)),
            Choice::Canvas(choice) => {
                if self.document.is_some() {
                    window.focus(&self.focus, cx);
                }
                self.run_canvas_choice(choice, window, cx);
            }
            Choice::Bookmark(target, choice) => {
                self.apply_bookmark_choice(target, choice, window, cx)
            }
        }
    }

    /// Shows in the open menu what a style control has just changed.
    pub(super) fn update_menu(
        &mut self,
        change: impl FnOnce(&mut Vec<ui::MenuEntry<Choice>>),
        cx: &mut Context<Self>,
    ) {
        if let Some((menu, _)) = &self.controls.menu {
            menu.update(cx, |menu, cx| menu.update_entries(change, cx));
        }
    }

    /// Closes this view's menu, as when what it acts on is gone.
    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((menu, _)) = &self.controls.menu {
            menu.update(cx, |menu, cx| menu.close(window, cx));
        }
    }

    /// The file this view's document was opened from or last saved to.
    pub(crate) fn file(&self, cx: &App) -> Option<PathBuf> {
        self.saved_path(cx).map(std::path::Path::to_path_buf)
    }

    pub(crate) fn has_job_question(&self) -> bool {
        matches!(
            self.controls.dialog.as_ref().map(|d| &d.panel),
            Some(Panel::Password(_) | Panel::PrintConfirm { .. })
        )
    }

    fn show_panel(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        // A dialog takes over from an open menu or inline editor after committing it.
        self.commit_inline_editors(window, cx);
        self.close_menu(window, cx);
        // Another dialog in place of the question whether to close leaves that close unanswered.
        if self.controls.deciding_close().is_some() && self.controls.closing.is_none() {
            self.dismiss(window, cx);
        }
        if matches!(panel, Panel::Updates { .. }) {
            update::clear_offer_toast(cx);
        }
        // Replacing a dialog (for example, Recents with Clear Recent) must
        // return to the original control, not the newly retired dialog.
        let previous = self
            .controls
            .dialog
            .take()
            .map(|dialog| dialog.previous)
            .or_else(|| window.focused(cx))
            .unwrap_or_else(|| self.focus.clone());
        self.controls.dialog = Some(Dialog {
            panel,
            focus: cx.focus_handle(),
            previous,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            deferred: None,
        });
        if self.has_job_question() {
            crate::workspace::window::focus_after_question(self, window, cx);
        } else {
            window.focus(&self.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(crate) fn updates_dialog_open(&self) -> bool {
        self.controls
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.panel, Panel::Updates { .. }))
    }

    pub(crate) fn open_updates_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.updates_dialog_open() {
            update::clear_offer_toast(cx);
            return true;
        }
        if self.controls.dialog.is_some() {
            return false;
        }
        self.show_panel(Panel::Updates { selected: None }, window, cx);
        true
    }

    pub(crate) fn close_updates_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates_dialog_open() {
            self.dismiss(window, cx);
        }
    }

    pub(super) fn close_optimize(&mut self) {
        self.controls.parked = Parked::default();
        if self
            .controls
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.panel, Panel::Optimize(_)))
        {
            self.controls.dialog = None;
        }
    }

    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job_question = self.has_job_question();
        if let Some(dialog) = self.controls.dialog.take() {
            if job_question {
                crate::workspace::window::focus_after_question(self, window, cx);
            } else if self.pane_visible {
                window.focus(&dialog.previous, cx);
            }
            match dialog.panel {
                Panel::ConfirmClose { scope, .. } => {
                    crate::workspace::attention::cancel_for(
                        window.window_handle().window_id(),
                        crate::workspace::attention::Reason::from_scope(scope),
                        cx,
                    );
                    cx.emit(super::TabEvent::Cancelled(scope));
                    if let Some(redo) = dialog.deferred {
                        self.history(redo, cx);
                    }
                }
                Panel::PrintConfirm { prepared, .. } => {
                    self.finish_pdf(prepared.attempt, true, window, cx);
                    self.print_cancelled(cx)
                }
                Panel::Updates { .. } if update::held(cx) => {
                    crate::workspace::attention::cancel_for(
                        window.window_handle().window_id(),
                        crate::workspace::attention::Reason::UpdateRestart,
                        cx,
                    );
                    update::perform(update::Command::Cancel, cx)
                }
                Panel::Ocr(_) => self.acknowledge_ocr(cx),
                Panel::Password(_) => self.password_cancelled(cx),
                Panel::Unprotected(notice) => self.unprotected_cancelled(notice, window, cx),
                Panel::StopOcr(question) => self.stop_ocr_cancelled(question, cx),
                Panel::Optimize(ref optimize) if optimize.running() => {
                    self.controls.parked.optimize = Some(dialog);
                }
                Panel::Equalize(dialog) => dialog.stop(),
                _ => {}
            }
            cx.notify();
        }
    }

    /// Opens the inline toolbar page editor (`PdfPageDropdown.vue`), or the same
    /// editor over the pages in fullscreen. No-op when no document pages are loaded.
    pub(super) fn open_page_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages().is_empty()
            || self.controls.settings_page.is_some()
            || self.controls.combine_page.is_some()
            || self.controls.task_manager_page.is_some()
            || self.scan_open()
            || self.controls.dialog.is_some()
        {
            return;
        }
        self.close_menu(window, cx);
        self.commit_zoom_popover(FocusReturn::None, window, cx);
        self.wheel.fence();
        self.entry.clear();
        if let Some(editor) = &self.controls.page_editor {
            let focus = editor.field.focus_handle(cx);
            let field = editor.field.clone();
            window.focus(&focus, cx);
            field.update(cx, |field, cx| field.select_all_text(window, cx));
            cx.notify();
            return;
        }
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let label = text(cx, "annotations.page");
        let compact = f32::from(window.viewport_size().width) <= 520.0;
        let align = if compact {
            gpui::TextAlign::Center
        } else {
            gpui::TextAlign::Right
        };
        let initial = self.page_text();
        let field = cx.new(|cx| Field::inline_page(initial.clone(), label, align, scale, cx));
        let focus = field.focus_handle(cx);
        let blur = cx.on_blur(&focus, window, |viewer, window, cx| {
            viewer.blur_page_editor(window, cx);
        });
        self.controls.page_editor = Some(PageEditor {
            field,
            synced_page: self.page,
            synced_text: initial,
            fullscreen: shell::fullscreen(window),
            _blur: blur,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Commits the inline page editor: valid printed labels or ordinals jump,
    /// invalid values go nowhere and close. An active IME composition is never
    /// broken by commit or blur.
    pub(super) fn commit_page_editor(
        &mut self,
        return_focus: FocusReturn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.controls.page_editor.as_ref() else {
            return;
        };
        if editor.field.read(cx).is_composing() {
            return;
        }
        let Some(editor) = self.controls.page_editor.take() else {
            return;
        };
        if editor.field.read(cx).text() != editor.synced_text
            && let Some(page) = self.entry_target(editor.field.read(cx))
        {
            self.explicit_jump(page, cx);
        }
        match return_focus {
            FocusReturn::Page => window.focus(&self.focus, cx),
            FocusReturn::Button => window.focus(&self.controls.page_button_focus, cx),
            FocusReturn::None => {}
        }
        cx.notify();
    }

    /// Cancels the inline page editor without changing the page.
    pub(super) fn cancel_page_editor(
        &mut self,
        return_focus: FocusReturn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controls.page_editor.take().is_some() {
            match return_focus {
                FocusReturn::Page => window.focus(&self.focus, cx),
                FocusReturn::Button => window.focus(&self.controls.page_button_focus, cx),
                FocusReturn::None => {}
            }
            cx.notify();
        }
    }

    /// Commits on blur or outside click without stealing focus back to the page button.
    pub(super) fn blur_page_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_page_editor(FocusReturn::None, window, cx);
    }

    /// Resyncs the inline page editor text when the current page changes while editing.
    pub(super) fn sync_page_editor_text(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let page = self.page;
        let text = self.page_text();
        if let Some(editor) = &mut self.controls.page_editor
            && editor.synced_page != page
        {
            editor.synced_page = page;
            editor.synced_text.clone_from(&text);
            editor
                .field
                .update(cx, |field, cx| field.sync_text(&text, false, window, cx));
        }
    }

    /// Toggles the anchored zoom popover (`PdfZoomDropdown.vue`).
    pub(super) fn toggle_zoom_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.zoom_popover.is_some() {
            self.commit_zoom_popover(FocusReturn::Page, window, cx);
        } else {
            self.open_zoom_popover(window, cx);
        }
    }

    /// An explicit scale choice owns the view until a fresh wheel contact.
    fn command_zoom(&mut self, zoom: Zoom, centre: (f64, f64)) {
        self.wheel.fence();
        self.zoom_to(zoom, centre);
    }

    /// Opens the anchored zoom popover with presets and inline custom zoom input.
    pub(crate) fn open_zoom_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document.is_none()
            || shell::fullscreen(window)
            || self.controls.settings_page.is_some()
            || self.controls.combine_page.is_some()
            || self.controls.task_manager_page.is_some()
            || self.scan_open()
            || self.controls.dialog.is_some()
        {
            return;
        }
        self.close_menu(window, cx);
        self.commit_inline_editors(window, cx);
        let scale = cx.global::<Settings>().active.scale();
        let label = text(cx, "zoom.custom");
        let percent = self.zoom_percent().to_string();
        let field = cx.new(|cx| Field::inline_zoom(percent.clone(), label, scale, cx));
        let focus = field.focus_handle(cx);
        let select_field = field.clone();
        let on_focus = cx.on_focus(&focus, window, move |_, window, cx| {
            select_field.update(cx, |field, cx| field.select_all_text(window, cx));
        });
        let popover_focus = cx.focus_handle();
        let blur = cx.on_focus_out(&popover_focus, window, |viewer, _, window, cx| {
            viewer.commit_zoom_popover(FocusReturn::None, window, cx);
        });
        let viewer = cx.entity().downgrade();
        let shown = ui::menu::Shown::popover(window, cx, move |window, cx| {
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.commit_zoom_popover(FocusReturn::Page, window, cx)
            });
        });
        self.controls.zoom_popover = Some(ZoomPopover {
            field,
            focus: popover_focus,
            synced_percent: percent,
            _focus: on_focus,
            _blur: blur,
            _shown: shown,
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Commits a valid edited custom zoom value on blur or leave, keeping the
    /// current zoom unchanged when empty, invalid, or untouched, then closes.
    pub(super) fn commit_zoom_popover(
        &mut self,
        return_focus: FocusReturn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(popover) = self.controls.zoom_popover.as_ref() else {
            return;
        };
        if popover.field.read(cx).is_composing() {
            return;
        }
        let parsed = popover.field.read(cx).entry().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed == popover.synced_percent {
                return None;
            }
            ui::parse_localized_number(trimmed, Some("%")).filter(|v| *v > 0.0)
        });
        if let Some(percent) = parsed {
            let clamped = crate::layout::clamp_manual_zoom(percent / 100.0);
            let centre = self.centre();
            self.zoom_to(Zoom::Manual(clamped), centre);
        }
        self.close_zoom_popover(return_focus, window, cx);
    }

    /// Single owner for committing every active inline editor, applied before it
    /// returns (never through a queued event: Save reads the edits next), when focus or
    /// UI context leaves it (click elsewhere, Tab, panel/tab/mode switch,
    /// starting a command, Save, or closing). Escape cancels; empty/invalid
    /// values keep the previous value; open notes/labels keep their own lifecycle.
    pub(crate) fn commit_inline_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_editors_except(false, window, cx);
    }

    /// Applies what every inline editor shows before the system ends the app, even the part of a bookmark title
    /// an input method still composes: nobody can finish it.
    pub(crate) fn keep_typed_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_rename(window, cx);
        self.commit_inline_editors(window, cx);
    }

    /// Commits inline editors for update-restart preparation, keeping an unfocused composing
    /// bookmark rename before drafts are written and proved.
    pub(crate) fn commit_inline_editors_for_restart(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.keep_unfocused_composing_rename(window, cx);
        self.commit_inline_editors(window, cx);
    }

    /// Whether a field that changes the document holds a value `commit_inline_editors` would apply.
    pub(super) fn has_typed_value(&self, cx: &App) -> bool {
        self.has_typed_style(cx)
            || self.tab.sidebar.as_ref().is_some_and(|sidebar| {
                sidebar
                    .outline
                    .rename
                    .as_ref()
                    .is_some_and(|rename| rename.changed(cx))
                    || sidebar
                        .numbering
                        .as_ref()
                        .is_some_and(|numbering| numbering.opening_field().read(cx).typed(cx))
            })
    }

    fn commit_inline_editors_except(
        &mut self,
        keep_page_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_rename_on_leave(window, cx);
        if !keep_page_editor {
            self.commit_page_editor(FocusReturn::None, window, cx);
        }
        self.commit_zoom_popover(FocusReturn::None, window, cx);
        self.commit_style_inline_editors(window, cx);
        if let Some(page) = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|sidebar| sidebar.numbering.as_ref())
            .and_then(|numbering| numbering.commit_inline(cx))
        {
            self.set_opening_page(Some(page), cx);
        }
        self.commit_settings_inline_editors(window, cx);
        self.scan_commit_active_numbers(cx);
    }

    pub(super) fn close_zoom_popover(
        &mut self,
        return_focus: FocusReturn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controls.zoom_popover.take().is_some() {
            match return_focus {
                FocusReturn::Page => window.focus(&self.focus, cx),
                FocusReturn::Button => window.focus(&self.controls.zoom_button_focus, cx),
                FocusReturn::None => {}
            }
            cx.notify();
        }
    }

    pub(super) fn apply_zoom_preset(
        &mut self,
        scale: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let centre = self.centre();
        self.command_zoom(
            Zoom::Manual(crate::layout::clamp_manual_zoom(scale)),
            centre,
        );
        self.close_zoom_popover(FocusReturn::Page, window, cx);
    }

    /// Applies the custom zoom percentage on Enter (`PdfZoomDropdown.vue::applyCustomZoom`).
    pub(super) fn commit_zoom_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popover) = self.controls.zoom_popover.as_ref() else {
            return;
        };
        if popover.field.read(cx).is_composing() {
            return;
        }
        let parsed = popover
            .field
            .read(cx)
            .entry()
            .and_then(|raw| ui::parse_localized_number(raw, Some("%")))
            .filter(|v| *v > 0.0);
        if let Some(percent) = parsed {
            let clamped = crate::layout::clamp_manual_zoom(percent / 100.0);
            let centre = self.centre();
            self.command_zoom(Zoom::Manual(clamped), centre);
            self.close_zoom_popover(FocusReturn::Page, window, cx);
        } else {
            let current = self.zoom_percent().to_string();
            if let Some(popover) = &mut self.controls.zoom_popover {
                popover.synced_percent = current.clone();
                popover.field.update(cx, |field, cx| {
                    field.sync_text(&current, true, Some(window), cx)
                });
            }
            cx.notify();
        }
    }

    /// Keeps open inline toolbar editors synchronized with document state on render.
    pub(super) fn sync_inline_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.controls.page_editor {
            if editor.fullscreen != shell::fullscreen(window) {
                // Escape left fullscreen: a half-typed page goes nowhere.
                self.cancel_page_editor(FocusReturn::Page, window, cx);
            } else if self.pages().is_empty()
                || self.controls.settings_page.is_some()
                || self.controls.task_manager_page.is_some()
                || self.scan_open()
            {
                self.commit_page_editor(FocusReturn::None, window, cx);
            } else {
                self.sync_page_editor_text(Some(window), cx);
            }
        }
        if self.controls.zoom_popover.is_some() {
            if self.document.is_none()
                || self.controls.settings_page.is_some()
                || self.controls.task_manager_page.is_some()
                || self.scan_open()
            {
                self.commit_zoom_popover(FocusReturn::None, window, cx);
            } else {
                let percent = self.zoom_percent().to_string();
                if let Some(popover) = &mut self.controls.zoom_popover
                    && popover.synced_percent != percent
                {
                    popover.synced_percent = percent.clone();
                    popover.field.update(cx, |field, cx| {
                        field.sync_text(&percent, false, Some(window), cx)
                    });
                }
            }
        }
    }

    /// A15: the page a typed printed label or ordinal names, if it exists.
    pub(super) fn entry_target(&self, field: &Field) -> Option<usize> {
        let labels = self.document.as_ref().map(|doc| &doc.labels)?;
        labels.find(field.entry()?, self.pages().len())
    }

    /// The current page as the toolbar and the page field show it: the
    /// printed label when the document has labels.
    pub(super) fn page_text(&self) -> String {
        self.document
            .as_ref()
            .and_then(|doc| doc.labels.label(self.page))
            .unwrap_or_else(|| self.page.to_string())
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        self.controls.picker = true;
        let response = shell::picker::Files::Open.pick(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = response.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.controls.picker = false;
                if let Some(previous) = previous {
                    window.focus(&previous, cx);
                }
                match outcome {
                    Ok(Ok(Some(paths))) => application::submit(paths, cx),
                    Ok(Ok(None)) => {}
                    _ => viewer.open_error("errors.file.open", None, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The open dialog for the diagnostic log: its kind, its rows by id and the selected row, so a
    /// lane walks it with real keys (M18).
    pub(super) fn dialog_json(&self, cx: &App) -> serde_json::Value {
        let Some(dialog) = &self.controls.dialog else {
            return serde_json::Value::Null;
        };
        let (kind, rows): (&str, Vec<String>) = match &dialog.panel {
            Panel::Ocr(_) => ("ocr", self.ocr_row_ids(cx)),
            Panel::Crop(_) => ("crop", Vec::new()),
            Panel::Extract(state) => ("extract", state.rows()),
            Panel::Equalize(_) => ("equalize", self.equalize_rows()),
            Panel::Output(dialog) => ("output", dialog.ids()),
            Panel::Password(_) => ("password", self.password_rows(cx)),
            Panel::Unprotected(_) => ("unprotected", self.unprotected_rows()),
            Panel::AgentSave(_) => ("assistant-save", vec!["cancel".into(), "save".into()]),
            Panel::Optimize(_) => ("optimize", self.optimize_rows()),
            Panel::MoreTools(sheet) => ("more-tools", sheet.row_ids()),
            Panel::SaveLog(_) => ("save-log", Vec::new()),
            Panel::ConfirmClose { .. } => ("confirm-close", Vec::new()),
            Panel::StopOcr(_) => ("stop-ocr", Vec::new()),
            _ => ("other", Vec::new()),
        };
        json!({"panel": kind, "rows": rows, "selected": dialog.selected})
    }

    /// The row of one command: its availability, checked state, shortcut and icon.
    fn command_item(
        &self,
        action: Action,
        key: &'static str,
        state: crate::shell::commands::State,
        pages: Targets,
        cx: &App,
    ) -> ui::MenuItem<Choice> {
        // With no page selected a crop is for the page it is drawn on, not for the current page.
        // Export also needs the explicit selection, since no checks means all pages.
        let pages = if matches!(
            action,
            Action::Reader(Command::Crop) | Action::ExportPdf | Action::ConvertDjvu
        ) {
            self.selected_page_targets()
        } else {
            pages
        };
        let item = ui::MenuItem::new(
            Choice::Command {
                action,
                target: state.target,
                pages: Some(pages),
            },
            text(cx, key),
        )
        .disabled(!state.enabled)
        .shortcut(action.hint())
        .icon(shell::menu_icons::icon(action));
        if state.selected {
            item.checked(true)
        } else {
            item
        }
    }

    fn command_entries(
        &self,
        candidates: &[Action],
        focus: Focus,
        cx: &App,
    ) -> Vec<ui::MenuEntry<Choice>> {
        let pages = self.page_targets();
        let show_disabled = candidates == ANNOTATE_MENU || candidates == SCAN_OCR_MENU;
        candidates
            .iter()
            .copied()
            .filter_map(|action| {
                let state = action.state(focus);
                if !state.enabled && !show_disabled && action != Action::Reader(Command::Save) {
                    return None;
                }
                let key = match action {
                    Action::Image => "menu.insertImageFromFile",
                    Action::Reader(Command::ScanCleanup) => "toolbar.cleanUpScan",
                    Action::Reader(Command::Ocr) => "toolbar.recognizeText",
                    Action::Reader(Command::ToggleTextReview) => "toolbar.reviewText",
                    _ => action.descriptor().1,
                };
                Some(
                    self.command_item(action, key, state, pages.clone(), cx)
                        .into(),
                )
            })
            .collect()
    }

    /// A toolbar dropdown named `label`, under `trigger` (its toolbar id) or at the pointer.
    pub(super) fn open_command_menu(
        &mut self,
        candidates: &[Action],
        trigger: &'static str,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.focus_state(window, cx);
        let entries = self.command_entries(candidates, focus, cx);
        let save = trigger == "save";
        let anchor = match self.buttons.iter().find(|(id, _)| *id == trigger) {
            Some((_, bounds)) if !save => ui::MenuAnchor::BelowEnd(*bounds),
            Some((_, bounds)) => ui::MenuAnchor::Below(*bounds),
            None => ui::MenuAnchor::Point(window.mouse_position()),
        };
        self.open_menu(
            text(cx, label),
            entries,
            anchor,
            ui::menu::MenuLayout::Toolbar(if save {
                ui::tokens::TOOLBAR_SAVE_MENU_MIN_WIDTH
            } else {
                ui::tokens::TOOLBAR_APP_MENU_MIN_WIDTH
            }),
            window,
            cx,
        );
        self.controls.menu_trigger = Some(trigger);
    }

    pub(super) fn jump_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.pages().len();
        if count == 0 {
            return;
        }
        // Stable (`PdfPageDropdown.vue`): First/Last close the inline editor.
        self.controls.page_editor = None;
        let target = if last { count } else { 1 };
        if target != self.page {
            self.explicit_jump(target, cx);
        }
        cx.notify();
    }

    pub(crate) fn run_action(
        &mut self,
        action: Action,
        source: Origin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.document.as_ref().map(|doc| doc.id);
        self.dispatch(action, source, target, window, cx);
    }

    /// Handles text-aware `field::Undo` and `field::Redo` once they bubble past
    /// any focused `Field`: defers on `ConfirmClose` (E018), routes to scan
    /// cleanup while focused (A22), else runs document undo/redo.
    pub(crate) fn handle_undo_redo(
        &mut self,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = &mut self.controls.dialog {
            if matches!(dialog.panel, Panel::ConfirmClose { .. }) {
                dialog.deferred = Some(redo);
            }
            return;
        }
        if self.accepts_input() && self.scan_focused(window) {
            self.scan_step(redo, cx);
            cx.notify();
            return;
        }
        if self
            .editor
            .draft_focus(cx)
            .is_some_and(|focus| focus.is_focused(window))
        {
            if self.editor.composing_sticky_note() {
                return;
            }
            let focus = self.focus_state(window, cx);
            if focus.saving || !focus.pdf || !(focus.editable || focus.can_annotate) {
                return;
            }
            if !redo && self.has_unsaved_note(cx) {
                self.after_note(window, cx, |viewer, _, cx| {
                    viewer.history(false, cx);
                });
            } else if (!redo && focus.undo) || (redo && !self.has_unsaved_note(cx) && focus.redo) {
                self.history(redo, cx);
            }
            return;
        }
        let command = if redo { Command::Redo } else { Command::Undo };
        self.platform(Action::Reader(command), window, cx);
    }

    /// Handles `field::Paste` once it bubbles past any focused `Field`: pastes
    /// into the password dialog's field when open, else pastes an image into
    /// the document.
    pub(crate) fn handle_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.password_paste(window, cx) {
            return;
        }
        self.platform(Action::PasteImage, window, cx);
    }

    /// Whether a workspace-level action (tabs, panes, window) may run now
    /// without violating dialog or conversion isolation.
    pub(crate) fn accepts_workspace_action(
        &self,
        action: Action,
        window: &Window,
        cx: &App,
    ) -> bool {
        if self.converting() {
            return matches!(
                action,
                Action::NewTab | Action::ReopenClosedTab | Action::NextTab | Action::PreviousTab
            );
        }
        action.state(self.focus_state(window, cx)).enabled
    }

    pub(super) fn platform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.document.as_ref().map(|doc| doc.id);
        self.dispatch(action, Origin::Platform, target, window, cx);
    }

    /// A right-click at `position` on one-based `page`, or beside the pages, opens the page menu
    /// there. Its commands act on that page, or on the selection when it holds the page, as they
    /// were when it opened (T1): the current page and the selection may change before a row is
    /// chosen.
    pub(super) fn page_menu(
        &mut self,
        page: Option<usize>,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_input() || !update::accepting(cx) {
            return;
        }
        let focus = self.focus_state(window, cx);
        let entries = self.page_menu_rows(page, focus, cx);
        let label = text(cx, "contextMenu.pageMenu");
        self.open_menu(
            label,
            entries,
            ui::MenuAnchor::Point(position),
            ui::tokens::CONTEXT_MENU_PREFERRED_WIDTH,
            window,
            cx,
        );
    }

    fn page_menu_rows(
        &self,
        page: Option<usize>,
        focus: Focus,
        cx: &App,
    ) -> Vec<ui::MenuEntry<Choice>> {
        let targets = match page {
            Some(page) => self.page_targets_at(page),
            None => self.page_targets(),
        };
        let mut entries = self.page_menu_entries(targets, focus, cx);
        if page.is_some() && !focus.pdf && !entries.is_empty() {
            // A DjVu page has no menu of its own when no text is selected.
            let copy = ui::MenuItem::new(
                Choice::Canvas(CanvasChoice::CopySelection),
                text(cx, "contextMenu.copyTextToClipboard"),
            )
            .shortcut(Action::Copy.hint())
            .disabled(true);
            entries.insert(0, ui::MenuEntry::Separator);
            entries.insert(0, copy.into());
        }
        entries
    }

    pub(super) fn dispatch(
        &mut self,
        action: Action,
        source: Origin,
        target: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_on(action, source, target, None, window, cx);
    }

    /// `dispatch` with the pages a page command acts on, when they were taken before (T1); otherwise
    /// they are the selection or the current page now.
    pub(super) fn dispatch_on(
        &mut self,
        action: Action,
        source: Origin,
        target: Option<u64>,
        pages: Option<Targets>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = (source, None, None);
        self.dispatch_for(action, origin, target, pages, window, cx);
    }

    pub(super) fn dispatch_for(
        &mut self,
        action: Action,
        (source, mut receipt, turn): (
            Origin,
            Option<super::editor::SaveReceipt>,
            Option<crate::assistant::scope::Turn>,
        ),
        target: Option<u64>,
        pages: Option<Targets>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if receipt.as_ref().is_some_and(|r| r.stale(self, cx))
            || turn
                .as_ref()
                .is_some_and(|turn| !self.agent_current(turn, cx))
        {
            return;
        }
        use Action::*;
        use Command::*;
        // Capture the clicked attempt before any note or picture can defer this command.
        let retry = (source == Origin::StatusBar)
            .then(|| self.shared()?.read(cx).failed_save)
            .flatten();
        if !update::accepting(cx) && !matches!(action, Reader(Settings)) {
            self.command_event(action, source, "restarting");
            return;
        }
        self.commit_inline_editors_except(
            matches!(
                action,
                Reader(PageNavigation) | FirstPage | LastPage | PreviousPage | NextPage
            ),
            window,
            cx,
        );
        if let Some(receipt) = receipt.as_mut() {
            receipt.prepared(self, cx);
            if receipt.stale(self, cx) {
                return;
            }
        }
        let mut focus = self.focus_state(window, cx);
        // A page menu can outlive the view's edit projection. Let the
        // document refuse these captured targets before starting a write.
        if !focus.editable
            && matches!(
                action,
                DeletePages
                    | RotatePagesClockwise
                    | RotatePagesCounterclockwise
                    | SetOpeningPage
                    | ResetOpeningPage
            )
            && let Some(targets) = &pages
            && targets.generation == self.shown_generation()
            && let Some(shared) = self.shared().map(|shared| shared.read(cx))
            && shared.current(targets.generation).is_err()
        {
            focus.editable = shared.edits.as_ref().is_some_and(PilotEdit::editable);
        }
        if let Some(targets) = &pages {
            focus.target_pages = targets.pages.len();
            if matches!(action, SetOpeningPage | ResetOpeningPage) {
                let [page] = targets.pages[..] else {
                    return;
                };
                focus.here = page;
            }
        }
        let state = action.state(focus);
        if !state.enabled || state.target != target {
            // Keep short saves from flashing the buttons grey, but answer a refused click.
            if state.target == target
                && !focus.modal
                && (focus.saving || focus.busy)
                && source != Origin::Agent
                && action.state(self.visual_focus_state(window, cx)).enabled
            {
                cx.emit(super::TabEvent::CommandRefused(
                    "errors.annotation.historyBusy",
                ));
            }
            self.command_event(
                action,
                source,
                if state.enabled {
                    "stale-target"
                } else {
                    "disabled"
                },
            );
            return;
        }
        if action == DeleteAnnotation
            && self.editor.composing()
            && let Some((_, edits)) = self.edit_snapshot()
            && let Some(error) = self
                .editor
                .selected
                .iter()
                .filter(|id| edits.get(id).is_some())
                .find_map(|id| edits.check_delete(id).err())
        {
            self.command_event(action, source, "refused");
            self.editor
                .feedback_error("errors.annotation.delete", &error);
            cx.notify();
            return;
        }
        if ((self.editor.label_draft().is_some() || self.has_unsaved_note(cx))
            && action.finishes_note())
            || (self.editor.image.is_some() && action.applies_picture())
        {
            // The action keeps its original target. Recheck availability on
            // completion, before recording or running it.
            self.command_event(action, source, "deferred");
            self.after_note(window, cx, move |viewer, window, cx| {
                if let Some(receipt) = receipt.as_mut() {
                    receipt.prepared(viewer, cx);
                }
                viewer.dispatch_for(action, (source, receipt, turn), target, pages, window, cx);
            });
            return;
        }
        self.command_event(action, source, "dispatched");
        let detail = json!({"id": action.descriptor().0, "source": format!("{source:?}")});
        let workspace_only = matches!(
            action,
            NewTab
                | ReopenClosedTab
                | NewWhiteboard
                | NextTab
                | PreviousTab
                | NewPaneRight
                | NewPaneDown
                | SplitRight
                | SplitDown
                | MoveTabToNewWindow
                | MergeWindows
                | ToggleAssistant
                | MaximizePane
                | CloseWindow
                | Quit
                | Close
        ) || (matches!(action, Reader(Settings) | CombineFiles | TaskManager)
            && !(self.document.is_none() && matches!(self.status, Status::Empty)));
        if workspace_only {
            self.record(json!({"event": "input", "kind": "command", "detail": detail}));
        } else {
            self.input("command", detail);
        }
        self.cancel_capture(cx);
        let centre = self.centre();
        match action {
            Reader(OpenFile) => self.choose(window, cx),
            ClearRecent => self.show_panel(Panel::ClearRecent, window, cx),
            Reader(Settings) => {
                if self.document.is_none() && matches!(self.status, Status::Empty) {
                    self.open_settings_page(window, cx);
                } else {
                    cx.emit(super::TabEvent::Workspace(Action::Reader(Settings)));
                }
            }
            Reader(Fullscreen) => {
                // The pressed button is about to leave the screen with the toolbar.
                window.focus(&self.focus, cx);
                self.close_zoom_popover(FocusReturn::None, window, cx);
                shell::toggle_fullscreen(window);
            }
            FirstPage | LastPage => {
                self.jump_edge(action == LastPage, cx);
                self.sync_page_editor_text(Some(window), cx);
            }
            PreviousPage | NextPage => {
                self.turn(action == NextPage);
                self.sync_page_editor_text(Some(window), cx);
            }
            Reader(PageNavigation) => self.open_page_editor(window, cx),
            Reader(ContinuousScroll) => self.set_continuous(!self.continuous),
            Reader(ViewMode) => {
                use crate::layout::ViewMode::*;
                self.set_view_mode(match self.view_mode {
                    Single => Facing,
                    Facing => FacingFirstSingle,
                    FacingFirstSingle => Single,
                })
            }
            ViewModeSingle => self.set_view_mode(crate::layout::ViewMode::Single),
            ViewModeFacing => self.set_view_mode(crate::layout::ViewMode::Facing),
            ViewModeFacingFirstSingle => {
                self.set_view_mode(crate::layout::ViewMode::FacingFirstSingle)
            }
            RightToLeftPages => self.set_right_to_left(!self.right_to_left()),
            EqualizePageWidths => {
                let next = !self.equalize_widths;
                self.set_equalize_widths(next);
                crate::shell::settings::Settings::set_preference(
                    crate::shell::settings::PreferenceEdit::EqualizePageWidths(next),
                    cx,
                );
                cx.notify();
            }
            PenTabletMode => {
                let next = !cx
                    .global::<crate::shell::settings::Settings>()
                    .active
                    .pen_tablet_mode;
                crate::shell::settings::Settings::set_preference(
                    crate::shell::settings::PreferenceEdit::PenTabletMode(next),
                    cx,
                );
                self.record(json!({
                    "event": "pen-tablet-mode",
                    "enabled": next,
                }));
                cx.notify();
            }
            Reader(DragMode | TextSelect) => {
                self.choose_pointer(action == Reader(DragMode), cx);
            }
            SelectAll => {
                // In the query field, Select All is the field's own.
                // In the thumbnail rail, Select All selects every page (SB-T9).
                if self
                    .tab
                    .sidebar
                    .as_ref()
                    .is_some_and(|s| s.focuses.rail.is_focused(window))
                {
                    let count = self.pages().len();
                    if count > 0 {
                        self.rail.selection.select_all(count);
                        self.rested = false;
                        self.input("select-all", json!({}));
                    }
                } else if self.focus.is_focused(window)
                    && !self.select_all_annotations(cx)
                    && let Some(document) = &mut self.document
                    && document.text.select_all_document(document.pages.len())
                {
                    self.input("select-all", json!({}));
                }
            }
            Find if source == Origin::Agent => self.focus_search(window, cx),
            Find => self.find(window, cx),
            ZoomToArea => self.toggle_area(cx),
            Reader(Zoom) | ZoomOut => {
                let delta = if action == ZoomOut { -1 } else { 1 };
                self.command_zoom(
                    super::Zoom::Manual(step_zoom(self.scale(self.viewport), delta)),
                    centre,
                );
            }
            Reader(ActualSize) => self.command_zoom(super::Zoom::Manual(1.0), centre),
            Reader(FitWidth) => self.command_zoom(super::Zoom::FitWidth, centre),
            Reader(FitHeight) => self.command_zoom(super::Zoom::FitHeight, centre),
            RotateLeft => self.rotate(3),
            RotateRight => self.rotate(1),
            Reader(QuickNote) => self.arm(super::editor::Tool::Note, cx),
            DeleteAnnotation => self.delete_annotation(cx),
            // A selection command can mark existing text. The agent's select_tool
            // only arms a gesture, even with a selection in the view.
            Highlight | Underline | StrikeOut | Squiggly
                if focus.has_selection && source != Origin::Agent =>
            {
                self.mark_selection(action, cx);
            }
            Highlight => self.arm(super::editor::Tool::Highlight, cx),
            Underline => self.arm(super::editor::Tool::Underline, cx),
            StrikeOut => self.arm(super::editor::Tool::StrikeOut, cx),
            Squiggly => self.arm(super::editor::Tool::Squiggly, cx),
            TextBox => self.arm(super::editor::Tool::Text, cx),
            Draw => self.arm(super::editor::Tool::Draw, cx),
            Rectangle | Circle | Line | Arrow => {
                use super::figures::Figure;
                let figure = match action {
                    Rectangle => Figure::Rectangle,
                    Circle => Figure::Circle,
                    Line => Figure::Line,
                    _ => Figure::Arrow,
                };
                self.arm(super::editor::Tool::Shape(figure), cx)
            }
            Image => self.pick_image(cx),
            PasteImage => {
                self.paste_image(cx);
            }
            Reader(Undo | Redo) => {
                // The Assistant's step does not take the reader away from the page.
                let turn = (source == Origin::Agent).then(|| turn.unwrap_or_default());
                self.step_history(action == Reader(Redo), turn, None, cx)
            }
            Reader(Save | SaveAs) | RepairAndSave => {
                use protected::Saving;
                let saving = if action == Reader(SaveAs) {
                    self.disarm_save_retry(cx);
                    Saving::another_copy(retry)
                } else if let Some(failure) = retry {
                    Saving::Retry(failure)
                } else if action == RepairAndSave {
                    Saving::Repair
                } else {
                    Saving::Save
                };
                self.keep_note_open_then(window, cx, move |viewer, window, cx| {
                    if let Some(receipt) = receipt.as_mut() {
                        receipt.prepared(viewer, cx);
                    }
                    viewer.save_guarded_with_receipt(saving, receipt, window, cx);
                });
            }
            Edit => {
                if !focus.sidebar {
                    self.toggle_sidebar(window, cx);
                }
                self.show_sidebar_panel(super::tab::Panel::Annotations, window, cx);
            }
            Copy => {
                self.copy_selection(CopyForm::Lines, cx);
            }
            CopyAsParagraphs => {
                self.copy_selection(CopyForm::Paragraphs, cx);
            }
            CopyPath => {
                // GPUI's write has no result. Confirm the clipboard contains the requested path.
                let copied = self
                    .saved_path(cx)
                    .and_then(|path| path.to_str())
                    .map(str::to_owned)
                    .is_some_and(|path| {
                        if crate::store::drill::fault() == Some("clipboard-write") {
                            return false;
                        }
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                        cx.read_from_clipboard()
                            .and_then(|item| item.text())
                            .as_ref()
                            == Some(&path)
                    });
                if !copied {
                    self.controls.error = Some(("assistant.copyFailed", None, None));
                }
            }
            Reader(NavigateBack) => self.navigate(crate::workspace::navigation::Step::Back, cx),
            Reader(NavigateForward) => {
                self.navigate(crate::workspace::navigation::Step::Forward, cx)
            }
            Reader(ToggleSidebar) => self.toggle_sidebar(window, cx),
            Reader(Ocr) => self.open_ocr(window, cx),
            Reader(ToggleTextReview) => self.toggle_review(window, cx),
            Reader(ScanCleanup) => self.toggle_scan(window, cx),
            Reader(ExportDocx) => {
                if self.exporting_docx() {
                    self.cancel_export(cx);
                } else {
                    self.open_output(action, window, cx);
                }
            }
            Reader(CaptureRegion) => self.arm_capture(window, cx),
            Reader(Print) | ExportPdf | ExportImages | ExportTiff | ConvertDjvu => {
                self.open_output_on(action, pages, window, cx)
            }
            Reader(PrintCurrentPage) => self.start_print(
                crate::output::Print::default(),
                vec![self.page as u32],
                self.shown_generation(),
                window,
                cx,
            ),
            CombineFiles => {
                if self.document.is_none() && matches!(self.status, Status::Empty) {
                    self.open_combine_page(window, cx);
                } else {
                    cx.emit(super::TabEvent::Workspace(Action::CombineFiles));
                }
            }
            TaskManager => {
                if self.document.is_none() && matches!(self.status, Status::Empty) {
                    self.open_task_manager_page(window, cx);
                } else {
                    cx.emit(super::TabEvent::Workspace(Action::TaskManager));
                }
            }
            Reader(OptimizePdfForInteraction) => self.optimize_open(window, cx),
            Reader(Crop) => {
                self.end_tool();
                let targets = pages.unwrap_or_else(|| self.selected_page_targets());
                let dialog = crop::CropDialog::new(targets, self.page, self.pages());
                self.show_panel(Panel::Crop(dialog), window, cx);
            }
            EqualizePageSizes => {
                let targets = pages.unwrap_or_else(|| self.page_targets());
                self.equalize_open(targets, window, cx);
            }
            RotatePagesClockwise | RotatePagesCounterclockwise => {
                let targets = pages.unwrap_or_else(|| self.menu_page_targets(source));
                if !targets.pages.is_empty() {
                    self.rotate_pages(action == RotatePagesClockwise, targets, None, cx);
                }
            }
            DeletePages => {
                let targets = pages.unwrap_or_else(|| self.selected_page_targets());
                self.delete_pages(targets, None, cx);
            }
            ExtractPages => {
                let targets = pages.unwrap_or_else(|| self.menu_page_targets(source));
                if !targets.pages.is_empty() {
                    self.request_extract_pages(targets, None, window, cx);
                }
            }
            AddWhiteboardPage => {
                window.focus(&self.focus, cx);
                self.add_whiteboard_page(cx);
            }
            InsertBlankPage => {
                window.focus(&self.focus, cx);
                let targets = pages.unwrap_or_else(|| self.page_targets());
                if let Some(page) = targets.pages.last() {
                    self.run_page_op(
                        crate::pilot_edit::PageOp::Blank {
                            after: page + 1,
                            whiteboard: false,
                        },
                        targets.generation,
                        cx,
                    );
                }
            }
            InsertPagesBefore => {
                let targets = pages.unwrap_or_else(|| self.page_targets());
                self.insert_pages(true, targets, cx)
            }
            InsertPagesAfter => match pages {
                Some(targets) => self.insert_pages(false, targets, cx),
                None => self.insert_pages_at(
                    self.pages().len() as u32,
                    false,
                    self.shown_generation(),
                    None,
                    cx,
                ),
            },
            MovePagesUp | MovePagesDown => {
                let targets = pages.unwrap_or_else(|| self.page_targets());
                self.move_pages_by(action == MovePagesDown, targets, cx)
            }
            NumberPages => self.open_number_pages(window, cx),
            SetOpeningPage => {
                // A page menu's one page, else the current page.
                let targets = pages.unwrap_or_else(|| Targets {
                    pages: vec![self.page.saturating_sub(1) as u32],
                    generation: self.shown_generation(),
                });
                if let [page] = targets.pages[..]
                    && self.targets_current(targets.generation, cx)
                {
                    self.set_opening_page(Some(page), cx)
                }
            }
            ResetOpeningPage => match pages {
                Some(targets) => {
                    if let [page] = targets.pages[..]
                        && self.targets_current(targets.generation, cx)
                        && focus.opening.flatten() == Some(page)
                    {
                        self.set_opening_page(None, cx);
                    }
                }
                None => self.set_opening_page(None, cx),
            },
            NewTab | ReopenClosedTab | NewWhiteboard | NextTab | PreviousTab | NewPaneRight
            | NewPaneDown | SplitRight | SplitDown | MoveTabToNewWindow | MergeWindows
            | ToggleAssistant | MaximizePane | CloseWindow | Quit => {
                cx.emit(super::TabEvent::Workspace(action));
            }
            Menu => {
                if matches!(source, Origin::Toolbar) {
                    self.open_more_tools(window, cx);
                } else {
                    let entries = self.app_menu_entries(window, cx);
                    let anchor = match self.controls.app_menu_at.take() {
                        Some(anchor) => anchor,
                        None => self.menu_button_anchor(window),
                    };
                    let label = text(cx, "toolbar.appMenu");
                    self.open_menu(
                        label,
                        entries,
                        anchor,
                        ui::tokens::TOOLBAR_APP_MENU_MIN_WIDTH,
                        window,
                        cx,
                    );
                }
            }
            SearchCommands => {
                // Choosing this item from an open menu runs inside `RichMenuPanel::choose_and_close`,
                // which borrows `Entity<Menu>` and immediately closes that menu on return. Defer
                // opening command search until the triggering menu finishes closing.
                if matches!(source, Origin::Menu) {
                    let viewer = cx.entity();
                    window.defer(cx, move |window, cx| {
                        viewer.update(cx, |viewer, cx| viewer.open_more_tools(window, cx));
                    });
                } else {
                    self.open_more_tools(window, cx);
                }
            }
            Close => cx.emit(super::TabEvent::CloseRequested),
        }
        cx.notify();
    }

    pub(super) fn activate_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let failed = (self.shared()).and_then(|shared| shared.read(cx).failed_save);
        let Some(dialog) = &mut self.controls.dialog else {
            return;
        };
        dialog.selected = index;
        match &dialog.panel {
            Panel::Updates { .. } | Panel::PrintConfirm { .. } | Panel::SaveLog(_) => {}
            Panel::ClearRecent => {
                self.dismiss(window, cx);
                if index == 1 {
                    session::clear_recent(cx);
                }
            }
            Panel::Ocr(_) | Panel::Output(_) => {}
            Panel::Crop(_) => return self.crop_row(index, delta, window, cx),
            Panel::Extract(state) if index == state.count() + 1 => {
                return self.confirm_extract_dialog(window, cx);
            }
            Panel::Extract(state) if index == state.count() => return self.dismiss(window, cx),
            Panel::Extract(_) => {
                if let Panel::Extract(state) = &mut dialog.panel {
                    state.toggle(index);
                    cx.notify();
                }
            }
            Panel::Equalize(_) => return,
            Panel::Password(_) => return self.password_row(index, window, cx),
            Panel::Unprotected(_) => return self.unprotected_row(index, window, cx),
            Panel::AgentSave(_) => return self.agent_save_row(index, window, cx),
            Panel::StopOcr(_) if index == 1 => return self.stop_ocr_and_go_on(window, cx),
            Panel::StopOcr(_) => return self.dismiss(window, cx),
            Panel::Optimize(_) => return self.optimize_row(index, window, cx),
            Panel::MoreTools(_) => return self.more_tools_activate_row(index, window, cx),
            Panel::ConfirmClose {
                target,
                scope,
                changes,
                save,
            } => {
                let current = self.next_document == *target;
                let close = save.discard_row(changes);
                if (1..close).contains(&index) && current {
                    let saving = match save {
                        CloseSave::Current => protected::Saving::Save,
                        CloseSave::Copy {
                            original: Some(path),
                        } if index == 2 => protected::Saving::Original(path.clone()),
                        CloseSave::Copy { .. } => protected::Saving::another_copy(failed),
                    };
                    let (scope, mut changes) = (*scope, changes.clone());
                    // Saving the PDF never confirms discarding its separate review draft.
                    changes.review = None;
                    if let Some(dialog) = self.controls.dialog.take() {
                        window.focus(&dialog.previous, cx);
                    }
                    crate::workspace::attention::cancel_for(
                        window.window_handle().window_id(),
                        crate::workspace::attention::Reason::from_scope(scope),
                        cx,
                    );
                    self.save_and_close(scope, changes, saving, window, cx);
                } else if index == close && current {
                    let event = super::TabEvent::Discarded {
                        scope: *scope,
                        changes: Box::new(changes.clone()),
                    };
                    if let Some(dialog) = self.controls.dialog.take() {
                        window.focus(&dialog.previous, cx);
                    }
                    cx.emit(event);
                } else {
                    self.dismiss(window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn shell_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if self.capture_key(event, window, cx) {
            return true;
        }
        // An open menu owns the keyboard: its own keys are bound actions, the rest go nowhere.
        if self.controls.menu_open(cx) {
            return true;
        }
        if self.converting() {
            if matches!(key, "escape" | "enter" | "space") && !m.modified() && !event.is_held {
                self.cancel_export(cx);
            }
            return true;
        }
        // A key in a dialog changes what it shows: the next settled frame is a new rest.
        if self.controls.dialog.is_some() {
            self.rested = false;
        }
        if matches!(
            self.controls.dialog.as_ref().map(|d| &d.panel),
            Some(Panel::Ocr(_))
        ) {
            return self.ocr_key(event, window, cx);
        }
        if let Some(dialog) = &mut self.controls.dialog {
            let len = match &dialog.panel {
                Panel::Updates { .. } => return self.updates_key(event, window, cx),
                Panel::ClearRecent | Panel::AgentSave(_) | Panel::StopOcr(_) => 2,
                Panel::Extract(state) => state.count() + 2,
                Panel::PrintConfirm { .. } => return self.print_confirm_key(event, window, cx),
                Panel::ConfirmClose { save, changes, .. } => save.discard_row(changes) + 1,
                Panel::Crop(_) => return self.crop_key(event, window, cx),
                Panel::Equalize(_) => {
                    if key == "escape" && !m.modified() && !event.is_held {
                        let running = matches!(
                            self.controls.dialog.as_ref().map(|d| &d.panel),
                            Some(Panel::Equalize(eq)) if eq.is_running()
                        );
                        if running {
                            if let Some(Dialog {
                                panel: Panel::Equalize(eq),
                                ..
                            }) = &mut self.controls.dialog
                            {
                                eq.stop();
                            }
                            cx.notify();
                        } else {
                            self.dismiss(window, cx);
                        }
                    } else if key == "tab" && !m.control && !m.platform && !m.alt {
                        if m.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                    }
                    return true;
                }
                Panel::Output(_) => return self.output_key(event, window, cx),
                Panel::Password(_) => return self.password_key(event, window, cx),
                Panel::Unprotected(notice) => notice.len(),
                Panel::Optimize(_) => return self.optimize_key(event, window, cx),
                Panel::MoreTools(_) => return self.more_tools_key(event, window, cx),
                Panel::SaveLog(_) => return self.save_log_key(event, window, cx),
                Panel::Ocr(_) => unreachable!("handled above"),
            };
            let selected = dialog.selected;
            match key {
                "escape" => self.dismiss(window, cx),
                "tab" | "down" | "up" if len > 0 => {
                    let back = key == "up" || (key == "tab" && m.shift);
                    dialog.selected = if back {
                        (selected + len - 1) % len
                    } else {
                        (selected + 1) % len
                    };
                    dialog.scroll.scroll_to_item(dialog.selected);
                    window.focus(&dialog.focus, cx);
                    cx.notify();
                }
                "space" | "enter" if !event.is_held => self.activate_row(selected, 1, window, cx),
                _ => {}
            }
            return true;
        }
        if self.controls.combine_page.is_some() && self.combine_key(event, window, cx) {
            return true;
        }
        if self.controls.task_manager_page.is_some() && self.task_manager_key(event, window, cx) {
            return true;
        }
        if key == "escape" && !m.modified() {
            if self.controls.zoom_popover.is_some() {
                self.close_zoom_popover(FocusReturn::Button, window, cx);
                return true;
            }
            if self.controls.error.is_some() || matches!(self.status, Status::Failed(_)) {
                self.clear_error(cx);
                return true;
            }
            if application::pending(cx) != 0 {
                application::cancel(cx);
                return true;
            }
            // Escape and the progress line's Cancel action share one stop request.
            if self.exporting() {
                self.cancel_export(cx);
                return true;
            }
            if self.controls.settings_page.is_some() {
                if !self.leave_about(window, cx) {
                    self.close_settings_page(window, cx);
                }
                return true;
            }
        }
        false
    }

    fn updates_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return true;
        }
        if matches!(key, "enter" | "space") && self.controls.shown_update != update::offer_frame(cx)
        {
            return true;
        }
        let presentation = update::dialog_presentation(cx);
        let enabled_indices: Vec<usize> = presentation
            .actions
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.disabled)
            .map(|(index, _)| index)
            .collect();
        let current_action = match self.controls.dialog.as_ref().map(|d| &d.panel) {
            Some(Panel::Updates { selected }) => *selected,
            _ => return true,
        };
        let current_index = current_action.and_then(|action| {
            presentation
                .actions
                .iter()
                .position(|item| item.action == action && !item.disabled)
        });
        match key {
            "escape" if !event.is_held => {
                self.dismiss(window, cx);
            }
            "tab" | "left" | "right" => {
                if !enabled_indices.is_empty() {
                    let back = key == "left" || (key == "tab" && m.shift);
                    let pos = current_index
                        .and_then(|idx| enabled_indices.iter().position(|i| *i == idx));
                    let next_pos = match (pos, back) {
                        (None, false) => 0,
                        (None, true) => enabled_indices.len() - 1,
                        (Some(at), false) => (at + 1) % enabled_indices.len(),
                        (Some(at), true) => {
                            (at + enabled_indices.len() - 1) % enabled_indices.len()
                        }
                    };
                    let next_action = presentation.actions[enabled_indices[next_pos]].action;
                    if let Some(Dialog {
                        panel: Panel::Updates { selected },
                        ..
                    }) = &mut self.controls.dialog
                    {
                        *selected = Some(next_action);
                    }
                    cx.notify();
                }
            }
            "enter" if !event.is_held => {
                let target = match (current_action, current_index) {
                    (_, Some(idx)) => Some(presentation.actions[idx].action),
                    (None, None) => presentation
                        .actions
                        .iter()
                        .find(|item| {
                            item.role == update::DialogButtonRole::Primary && !item.disabled
                        })
                        .map(|item| item.action),
                    // Previously focused action vanished on phase change: do not auto-consent.
                    (Some(_), None) => None,
                };
                if let Some(action) = target {
                    self.perform_updates_action(action, window, cx);
                }
            }
            "space" if !event.is_held => {
                if let Some(idx) = current_index {
                    let action = presentation.actions[idx].action;
                    self.perform_updates_action(action, window, cx);
                }
            }
            _ => {}
        }
        true
    }

    fn print_confirm_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return true;
        }
        let Some(Dialog {
            panel:
                Panel::PrintConfirm {
                    queues,
                    chosen,
                    footer_selected,
                    ..
                },
            ..
        }) = &mut self.controls.dialog
        else {
            return true;
        };
        let queue_len = queues.len();
        match key {
            "escape" if !event.is_held => {
                self.dismiss(window, cx);
            }
            "up" | "down" if queue_len > 0 => {
                let back = key == "up";
                *chosen = if back {
                    (*chosen + queue_len - 1) % queue_len
                } else {
                    (*chosen + 1) % queue_len
                };
                *footer_selected = None;
                cx.notify();
            }
            "tab" | "left" | "right" => {
                let back = key == "left" || (key == "tab" && m.shift);
                *footer_selected = if queue_len > 0 && key == "tab" {
                    match (*footer_selected, back) {
                        (None, false) => Some(0),
                        (Some(0), false) => Some(1),
                        (Some(1), false) => None,
                        (None, true) => Some(1),
                        (Some(1), true) => Some(0),
                        (Some(0), true) => None,
                        _ => None,
                    }
                } else {
                    match (*footer_selected, back) {
                        (None, false) => Some(0),
                        (None, true) => Some(1),
                        (Some(0), _) => Some(1),
                        (Some(1), _) => Some(0),
                        _ => Some(0),
                    }
                };
                cx.notify();
            }
            "enter" if !event.is_held => {
                if *footer_selected == Some(0) {
                    self.dismiss(window, cx);
                } else {
                    self.submit_print_confirm(window, cx);
                }
            }
            "space" if !event.is_held => match *footer_selected {
                Some(0) => self.dismiss(window, cx),
                Some(1) => self.submit_print_confirm(window, cx),
                _ => {}
            },
            _ => {}
        }
        true
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// A menu bar menu's rows: reader commands act on `target`; the rest dispatch their action.
fn menu_rows(
    items: Vec<gpui::MenuItem>,
    target: Option<u64>,
    strings: &crate::shell::catalog::Strings,
) -> Vec<ui::MenuEntry<Choice>> {
    let mut rows = Vec::new();
    for item in items {
        match item {
            gpui::MenuItem::Separator => rows.push(ui::MenuEntry::Separator),
            gpui::MenuItem::SystemMenu(_) => {}
            gpui::MenuItem::Submenu(menu) => {
                let icon = shell::menu_icons::submenu(&menu.name, strings);
                rows.push(ui::MenuEntry::Submenu {
                    label: menu.name,
                    icon,
                    disabled: menu.disabled,
                    entries: menu_rows(menu.items, target, strings),
                })
            }
            gpui::MenuItem::Action {
                name,
                action,
                os_action,
                checked,
                disabled,
                ..
            } => {
                let (choice, shortcut, icon) = if let Some(os_action) = os_action {
                    let shortcut = os_action_hint(os_action);
                    let icon = shell::menu_icons::os_action(os_action);
                    (Choice::Dispatch(Dispatch(action)), shortcut, icon)
                } else {
                    match Action::from_gpui_action(action.as_ref()) {
                        Some(command) => (
                            Choice::Command {
                                action: command,
                                target,
                                pages: None,
                            },
                            command.hint(),
                            shell::menu_icons::icon(command),
                        ),
                        None => {
                            let icon = shell::menu_icons::gpui_action(action.as_ref());
                            let shortcut = if action.as_any().is::<shell::commands::Minimize>() {
                                if cfg!(target_os = "macos") {
                                    "⌘M"
                                } else {
                                    "Ctrl+M"
                                }
                            } else if action.as_any().is::<shell::commands::Guide>()
                                && !cfg!(target_os = "macos")
                            {
                                "F1"
                            } else if action.as_any().is::<crate::field::NextMatch>() {
                                if cfg!(target_os = "macos") {
                                    "⌘G"
                                } else {
                                    "F3"
                                }
                            } else if action.as_any().is::<crate::field::PreviousMatch>() {
                                if cfg!(target_os = "macos") {
                                    "⇧⌘G"
                                } else {
                                    "Shift+F3"
                                }
                            } else {
                                ""
                            };
                            (
                                Choice::Dispatch(Dispatch(action)),
                                shortcut.to_owned(),
                                icon,
                            )
                        }
                    }
                };
                let mut row = ui::MenuItem::new(choice, name)
                    .shortcut(shortcut)
                    .icon(icon)
                    .disabled(disabled);
                if checked {
                    row = row.checked(true);
                }
                rows.push(row.into());
            }
        }
    }
    rows
}

fn os_action_hint(action: gpui::OsAction) -> String {
    let is_mac = cfg!(target_os = "macos");
    let primary = |key: &str| {
        if is_mac {
            format!("⌘{key}")
        } else {
            format!("Ctrl+{key}")
        }
    };
    match action {
        gpui::OsAction::Cut => primary("X"),
        gpui::OsAction::Copy => primary("C"),
        gpui::OsAction::Paste => primary("V"),
        gpui::OsAction::SelectAll => primary("A"),
        gpui::OsAction::Undo => primary("Z"),
        gpui::OsAction::Redo if is_mac => "⇧⌘Z".into(),
        gpui::OsAction::Redo => primary("Y"),
    }
}

#[cfg(test)]
#[gpui::test]
fn portioned_copy_reports_failure_even_if_tiles_change(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = super::tab::tests::editable_tab("copy-after-scroll", cx);
    view.update_in(cx, |viewer, _, cx| {
        let doc = viewer.document.as_mut().unwrap();
        assert!(doc.text.select_all_document(doc.pages.len()));
        viewer.copy_selection(CopyForm::Lines, cx);
        assert!(viewer.controls.copy_task.is_some());
        viewer.generation += 1;
    });
    cx.run_until_parked();
    cx.read(|cx| assert!(view.read(cx).controls.copy_notice.is_some()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn the_text_of_a_djvu_is_copied_from_its_page_menu(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = super::tab::tests::editable_tab("copy-djvu", cx);
    let at = |viewer: &Viewer, x: f64, y: f64| {
        // From the page's top left, in its own pixels.
        let place = viewer.document.as_ref().unwrap().text.placement(1).unwrap();
        let [a, _, _, d, e, f] = place.matrix;
        gpui::point(
            gpui::px((a * x + e) as f32),
            gpui::px((d * (1600. - y) + f) as f32),
        )
    };
    view.update_in(cx, |viewer, _, cx| viewer.become_djvu_for_test(cx));
    cx.run_until_parked();
    view.update_in(cx, |viewer, window, cx| {
        // A page without text: the pointer stays plain and Copy is there, but off.
        let text = &mut viewer.document.as_mut().unwrap().text;
        text.answer_djvu_for_test(
            1,
            json!({"text": "", "pageWidth": 1200, "pageHeight": 1600, "zones": []}),
        );
        let blank = at(viewer, 150., 120.);
        let text = &viewer.document.as_ref().unwrap().text;
        assert_eq!(text.cursor(blank), gpui::CursorStyle::Arrow);
        let focus = viewer.focus_state(window, cx);
        let copy = cx
            .global::<Settings>()
            .active
            .strings
            .text("contextMenu.copyTextToClipboard")
            .to_owned();
        let rows = viewer.page_menu_rows(Some(1), focus, cx);
        assert!(
            matches!(&rows[0], ui::MenuEntry::Item(row) if row.label.as_ref() == copy.as_str())
        );
        viewer.canvas_context_menu(blank, window, cx);
        assert!(viewer.controls.menu_open(cx));
        assert!(!viewer.controls.choices(cx).contains(&"copy-selection"));

        let word = |line: u32, text: &str, x: u32, y: u32| {
            json!({"type": "word", "lineId": line, "text": text,
                "xmin": x, "ymin": y, "xmax": x + 100, "ymax": y + 40})
        };
        let text = &mut viewer.document.as_mut().unwrap().text;
        text.answer_djvu_for_test(
            1,
            json!({"text": "Good\nmorning", "pageWidth": 1200, "pageHeight": 1600,
                "zones": [word(0, "Good", 100, 1460), word(1, "morning", 100, 1400)]}),
        );
        let (first, last) = (at(viewer, 110., 120.), at(viewer, 190., 180.));
        let text = &mut viewer.document.as_mut().unwrap().text;
        assert_eq!(text.cursor(first), gpui::CursorStyle::IBeam);
        text.begin(first, 1);
        text.extend(last);
        text.end();
        viewer.canvas_context_menu(first, window, cx);
        assert_eq!(
            viewer.controls.choices(cx),
            [
                "copy-selection",
                "copy-selection-paragraphs",
                "copy-selection-with-page",
                "search-selection"
            ]
        );
    });
    for (choice, expected) in [
        (CanvasChoice::CopySelection, "Good\nmorning"),
        (CanvasChoice::CopySelectionParagraphs, "Good morning"),
        (CanvasChoice::CopySelectionWithPage, "Good morning (p. 1)"),
    ] {
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_canvas_choice(choice, window, cx);
        });
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some(expected));
    }
    // Select All takes the page's text.
    view.update_in(cx, |viewer, window, cx| {
        viewer.document.as_mut().unwrap().text.clear();
        viewer.focus.focus(window, cx);
        let document = viewer.document.as_ref().map(|document| document.id);
        viewer.dispatch(Action::SelectAll, Origin::Keyboard, document, window, cx);
        assert_eq!(viewer.selected_text_for_test(), "Good\nmorning");
    });
    std::fs::remove_dir_all(dir).unwrap();
}

// Invoked by the scripted copy process test with its engine beside the executable.
#[cfg(all(test, unix))]
#[gpui::test]
fn streamed_copy_cites_only_words_using_the_original_labels(cx: &mut gpui::TestAppContext) {
    if std::env::var("EVB_COPY_CASE").as_deref() != Ok("quote") {
        crate::selection::copy::process_tests::run_copy_cases(
            "viewport::controls::streamed_copy_cites_only_words_using_the_original_labels",
            [("quote", None)],
        );
        return;
    }
    let (dir, view, cx) = super::tab::tests::editable_tab("streamed-quote", cx);
    view.update_in(cx, |viewer, _, cx| {
        let doc = viewer.document.as_mut().unwrap();
        doc.labels = crate::page_labels::PageLabels::from_ranges(
            &[crate::history::metadata::LabelRange {
                start_page: 1,
                style: Some("r".into()),
                prefix: String::new(),
                start_number: 13,
            }],
            4,
        );
        assert!(doc.text.select_all_document(4));
        viewer.copy_selection(CopyForm::WithPage, cx);
        viewer.document.as_mut().unwrap().labels = Default::default();
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("words (p. xiv)")
        );
        let toasts = view.read(cx).collect_toasts("tab", &view, cx);
        let notice = toasts
            .iter()
            .find(|t| t.id.as_ref() == "viewer-copy-tab")
            .unwrap();
        assert_eq!(
            notice.title.as_ref(),
            cx.global::<Settings>()
                .active
                .strings
                .text("errors.runtime.copied")
        );
        assert_eq!(
            notice.description.as_deref(),
            Some("Some text may be missing. Affected pages (2 of 4): 1–2.")
        );
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn a_quotation_is_copied_with_the_printed_page_it_comes_from(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = super::tab::tests::editable_tab("copy-with-page", cx);
    let copied = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    };
    let choose = |choice: CanvasChoice, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |viewer, window, cx| {
            viewer.run_canvas_choice(choice, window, cx);
        });
    };
    view.update_in(cx, |viewer, _, cx| {
        viewer.mount_selectable_text_for_test(cx);
    });
    choose(CanvasChoice::CopySelectionWithPage, cx);
    assert_eq!(copied(cx).as_deref(), Some("A😀 (p. 1)"));

    view.update_in(cx, |viewer, _, _| {
        let total = viewer.pages().len();
        viewer.document.as_mut().unwrap().labels = crate::page_labels::PageLabels::from_ranges(
            &[crate::history::metadata::LabelRange {
                start_page: 1,
                style: Some("r".into()),
                prefix: String::new(),
                start_number: 14,
            }],
            total,
        );
    });
    choose(CanvasChoice::CopySelectionWithPage, cx);
    assert_eq!(copied(cx).as_deref(), Some("A😀 (p. xiv)"));
    choose(CanvasChoice::CopySelectionParagraphs, cx);
    assert_eq!(copied(cx).as_deref(), Some("A😀"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[gpui::test]
fn window_annotate_menu_shows_the_panel_every_tool_and_image_commands(
    cx: &mut gpui::TestAppContext,
) {
    use crate::viewport::tab::tests::editable_tab;
    use ui::MenuEntry::{Item, Separator, Submenu};

    let (dir, view, cx) = editable_tab("window-annotate", cx);
    cx.update(|window, cx| {
        let strings = &cx.global::<Settings>().active.strings;
        let entries = view.read(cx).app_menu_entries(window, cx);
        let annotate = entries
            .iter()
            .find_map(|entry| match entry {
                Submenu { label, entries, .. }
                    if label.as_ref() == strings.text("mobile.annotate") =>
                {
                    Some(entries)
                }
                _ => None,
            })
            .expect("Annotate menu");
        let rows: Vec<&str> = annotate
            .iter()
            .map(|entry| match entry {
                Item(item) => item.label.as_ref(),
                Separator => "",
                _ => panic!("the Annotate menu has only commands and separators"),
            })
            .collect();
        let expected = [
            "toolbar.annotations",
            "",
            "annotations.draw",
            "annotations.text",
            "annotations.createNotes",
            "",
            "annotations.highlight",
            "annotations.underline",
            "annotations.strikethrough",
            "annotations.squiggly",
            "",
            "annotations.rectangle",
            "annotations.circle",
            "annotations.line",
            "annotations.arrow",
            "",
            "menu.insertImageFromFile",
            "menu.pasteImageFromClipboard",
        ]
        .map(|key| strings.text(key));
        assert_eq!(rows, expected);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
#[gpui::test]
fn save_options_show_disabled_save_on_a_clean_pdf(cx: &mut gpui::TestAppContext) {
    use crate::viewport::tab::tests::editable_tab;
    use ui::MenuEntry::Item;

    let (dir, view, cx) = editable_tab("save-options", cx);
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        let save = Action::Reader(Command::Save);
        let save_as = Action::Reader(Command::SaveAs);
        let entries = viewer.command_entries(&[save, save_as], viewer.focus_state(window, cx), cx);
        let [Item(save_row), Item(save_as_row)] = entries.as_slice() else {
            panic!("expected both Save and Save As");
        };
        assert_eq!(save_row.shortcut.as_ref(), save.hint());
        assert_eq!(save_as_row.shortcut.as_ref(), save_as.hint());
        assert!(save_row.disabled);
        assert!(!save_as_row.disabled);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
#[gpui::test]
fn annotation_parity_menu_lists_the_authoring_tools_before_a_selection(
    cx: &mut gpui::TestAppContext,
) {
    use crate::viewport::tab::tests::editable_tab;
    let (dir, view, cx) = editable_tab("annotation-menu", cx);
    let trigger = cx.read(|cx| {
        view.read(cx)
            .buttons
            .iter()
            .find(|(name, _)| *name == "toolbar-annotate")
            .unwrap()
            .1
            .center()
    });
    cx.simulate_click(trigger, gpui::Modifiers::none());
    cx.read(|cx| {
        let menu = &view.read(cx).controls.menu.as_ref().unwrap().0;
        let actions = menu
            .read(cx)
            .values()
            .iter()
            .map(|row| {
                let Choice::Command { action, .. } = row else {
                    panic!("expected an annotation command")
                };
                *action
            })
            .collect::<Vec<_>>();
        use Action::*;
        assert_eq!(
            actions,
            [
                Draw,
                TextBox,
                Reader(Command::QuickNote),
                Highlight,
                Underline,
                StrikeOut,
                Squiggly,
                Rectangle,
                Circle,
                Line,
                Arrow,
                Image,
                PasteImage,
                Edit
            ]
        );
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
#[gpui::test]
fn annotation_parity_tooltip_description_and_one_active_button_after_a_click(
    cx: &mut gpui::TestAppContext,
) {
    use crate::viewport::tab::tests::editable_tab;
    let (dir, view, cx) = editable_tab("note-tip", cx);
    cx.simulate_accessibility_activation();
    let center = cx.read(|cx| {
        view.read(cx)
            .buttons
            .iter()
            .find(|(name, _)| *name == "quick-note")
            .unwrap()
            .1
            .center()
    });
    cx.simulate_mouse_move(center, None, gpui::Modifiers::none());
    cx.simulate_click(center, gpui::Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(850));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let tree = window.debug_a11y_tree_json().expect("accessible controls");
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let control = |key| {
            let label = text(cx, key);
            tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .map(|n| &n["aria"])
                .find(|a| a["label"] == label)
                .expect("named toolbar button")
        };
        let note = control("annotations.createNotes");
        assert_eq!(
            note["description"],
            format!(
                "{}\n{}",
                text(cx, "annotations.placeHint"),
                text(cx, "annotations.pressAgainToStop")
            )
        );
        assert_eq!(note["toggled"], "True");
        assert!(note["selected"].is_null());
        for button in ["zoom.handTool", "zoom.textSelect"] {
            let state = control(button);
            assert_eq!(state["toggled"], "False", "{button} must be off");
            assert!(state["selected"].is_null());
        }
        let annotate = control("mobile.annotate");
        // It opens a menu; it is no toggle. A command that only runs has no state either.
        assert_eq!(annotate["expanded"], false);
        for plain in [annotate, control("pageDropdown.nextPage")] {
            assert!(plain["toggled"].is_null(), "{plain}");
            assert!(plain["selected"].is_null(), "{plain}");
        }
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
#[gpui::test]
fn copy_failure_has_localized_description_and_details(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{Strings, language};
    crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
        let strings = Strings::new(language("de"));
        cx.global_mut::<Settings>().active.strings = strings.clone();
        viewer.controls.copy_notice = Some((
            NoticeText::Key("errors.copy.failed"),
            Some("COPY_SENTINEL".into()),
        ));
        let toasts = viewer.collect_toasts("tab-1", &cx.entity(), cx);
        let toast = toasts
            .iter()
            .find(|t| t.id.as_ref() == "viewer-copy-tab-1")
            .unwrap();
        assert_eq!(
            toast.description.as_deref(),
            Some(strings.text("errors.copy.failed"))
        );
        assert!(
            toast
                .details
                .as_ref()
                .is_some_and(|d| d.contains("COPY_SENTINEL"))
        );
    });
}

#[cfg(test)]
#[gpui::test]
fn copy_evidence_survives_a_resident_selection(cx: &mut gpui::TestAppContext) {
    use crate::selection::{
        layer,
        tests::{inventory_empty, inventory_partial},
    };
    let (dir, view, cx) = super::tab::tests::editable_tab("partial-quote", cx);
    view.update_in(cx, |viewer, _, cx| {
        let doc = viewer.document.as_mut().unwrap();
        let place = doc.text.placement(1).unwrap();
        let mut layer = layer::Layer::default();
        layer.place((1..=3).map(|number| layer::Placement { number, ..place }));
        for (number, page) in [
            (1, inventory_empty()),
            (2, inventory_partial()),
            (3, inventory_empty()),
        ] {
            layer.request(number as u64, number);
            layer.receive(number as u64, Some(layer::PageData::Text(page)));
        }
        assert!(layer.select_all_document(3));
        doc.text = layer;
        viewer.copy_selection(CopyForm::WithPage, cx);
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("A😀 (p. 2)")
        );
        let toasts = viewer.collect_toasts("tab", &cx.entity(), cx);
        let notice = toasts
            .iter()
            .find(|t| t.id.as_ref() == "viewer-copy-tab")
            .expect("missing incomplete page warning");
        assert_eq!(notice.tone, ui::ToastTone::Warning);
        assert_eq!(
            notice.description.as_deref(),
            Some("Some text may be missing. Affected pages (1 of 3): 2.")
        );
    });
    std::fs::remove_dir_all(dir).unwrap();
}
