//! One snapshot drives menus, key dispatch, accessible actions and buttons.
//! The interpreter recomputes it before execution; labels never identify a target.
use super::catalog::Command;
use crate::field;
use crate::layout::ViewMode;
use gpui::{App, Global, KeyBinding, KeyBindingContextPredicate, KeyBindingMetaIndex, actions};
use std::rc::Rc;

/// Metadata tag identifying bindings installed by `bind_keys` so keyboard
/// layout switches can remap them in place without disturbing other contexts.
const APP_BINDINGS_META: KeyBindingMetaIndex = KeyBindingMetaIndex(0x4556_4201);

struct KeymapLayoutSubscription;

impl Global for KeymapLayoutSubscription {}

// One GPUI action per app/reader/workspace command. Text-aware Edit commands
// (`Cut`, `Copy`, `Paste`, `SelectAll`, `Undo`, `Redo`) reuse `field::*` so a
// focused text field handles them before they bubble to the document viewer.
actions!(
    workspace,
    [
        Open,
        Preferences,
        Fullscreen,
        Close,
        CheckForUpdates,
        About,
        Acknowledgements,
        Guide,
        KeyboardShortcuts,
        ReportProblem,
        TaskManager,
        ShowLog,
        SaveLog,
        Hide,
        HideOthers,
        ShowAll,
        Minimize,
        ZoomWindow,
        CloseWindow,
        BringAllToFront,
        Save,
        SaveAs,
        Print,
        PrintCurrentPage,
        ExportDocx,
        ExportPdf,
        ExportImages,
        ExportTiff,
        ConvertDjvu,
        RepairAndSave,
        OptimizePdf,
        CombineFiles,
        Find,
        PageNavigation,
        FirstPage,
        LastPage,
        PreviousPage,
        NextPage,
        ZoomIn,
        ZoomOut,
        ActualSize,
        FitWidth,
        FitHeight,
        EqualizePageWidths,
        HideMargins,
        RightToLeftPages,
        ZoomToArea,
        SelectDrawings,
        ContinuousScroll,
        CycleViewMode,
        ViewModeSingle,
        ViewModeFacing,
        ViewModeFacingFirstSingle,
        RotateViewClockwise,
        RotateViewCounterclockwise,
        DragMode,
        TextSelect,
        CaptureRegion,
        ToggleAnnotations,
        QuickNote,
        Highlight,
        Underline,
        StrikeOut,
        Squiggly,
        TextBox,
        Draw,
        Rectangle,
        Circle,
        Line,
        Arrow,
        InsertImage,
        PasteImage,
        DeleteAnnotation,
        InsertPagesBefore,
        InsertPagesAfter,
        InsertBlankPage,
        AddWhiteboardPage,
        RotatePagesClockwise,
        RotatePagesCounterclockwise,
        Crop,
        EqualizePageSizes,
        SplitPages,
        CombinePages,
        NumberPages,
        ExtractPages,
        DeletePages,
        SetOpeningPage,
        ResetOpeningPage,
        ScanCleanup,
        Ocr,
        ToggleTextReview,
        AppMenu,
        SearchCommands,
        NewTab,
        ReopenClosedTab,
        NextTab,
        PreviousTab,
        CloseOtherTabs,
        CloseTabsToRight,
        RevealInFolder,
        CopyPath,
        CopyAsParagraphs,
        NewPaneRight,
        NewPaneDown,
        SplitRight,
        SplitDown,
        MoveTabToNewWindow,
        MergeWindows,
        NavigateBack,
        NavigateForward,
        ToggleSidebar,
        ToggleAssistant,
        MaximizePane,
        PenTabletMode,
        NewWhiteboard,
        Quit,
        ClearRecent,
    ]
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Reader(Command),
    FirstPage,
    LastPage,
    PreviousPage,
    NextPage,
    ZoomOut,
    RotateLeft,
    RotateRight,
    ViewModeSingle,
    ViewModeFacing,
    ViewModeFacingFirstSingle,
    RightToLeftPages,
    EqualizePageWidths,
    HideMargins,
    Highlight,
    /// Text markups over the selected text (M17).
    Underline,
    StrikeOut,
    Squiggly,
    /// Arms a FreeText box at the next click (M17).
    TextBox,
    /// Arms freehand ink: each stroke is one annotation (M17).
    Draw,
    /// Arm a shape tool: a drag on a page draws the figure (M17).
    Rectangle,
    Circle,
    Line,
    Arrow,
    /// Places a PNG or JPEG file on the page in view (M17).
    Image,
    /// Places an image from the clipboard on the page in view (M17).
    PasteImage,
    /// Deletes the selected annotation (M17).
    DeleteAnnotation,
    Close,
    CloseWindow,
    Menu,
    SearchCommands,
    ClearRecent,
    Copy,
    /// Copies the selected text with its broken lines joined into paragraphs.
    CopyAsParagraphs,
    CopyPath,
    /// Selects the text of the pages in view (M16).
    SelectAll,
    /// Opens the sidebar on its search field (M16).
    Find,
    Edit,
    /// Arms one drag that zooms to the dragged area (#2510).
    ZoomToArea,
    /// Arms one drag that selects the drawings it touches.
    SelectDrawings,
    // Page operations (M18) on the page list's selection, else the current page.
    RotatePagesClockwise,
    RotatePagesCounterclockwise,
    DeletePages,
    ExtractPages,
    ExportPdf,
    ExportImages,
    ExportTiff,
    ConvertDjvu,
    InsertPagesBefore,
    InsertPagesAfter,
    InsertBlankPage,
    AddWhiteboardPage,
    /// Moves the selected pages one place up or down (the page list's keyboard move).
    MovePagesUp,
    MovePagesDown,
    /// Normalizes page sizes via vector transform only (D49, Next only).
    EqualizePageSizes,
    /// Each double page becomes two pages.
    SplitPages,
    /// A new copy with two pages on each sheet.
    CombinePages,
    /// Printed page labels for the selection, a range or every page (M18).
    NumberPages,
    /// Makes the current page the one the document opens on, or the default again (M18).
    SetOpeningPage,
    ResetOpeningPage,
    /// Rebuilds the PDF's structure, validates it and saves it to its file (M18).
    RepairAndSave,
    /// Combine Files to PDF (M18): files and images into one new PDF.
    CombineFiles,
    /// Task Manager page showing live memory, CPU, caches, and safe stop/restart controls.
    TaskManager,
    // Workspace commands (M14): the window in front runs them.
    NewTab,
    ReopenClosedTab,
    NextTab,
    PreviousTab,
    NewPaneRight,
    NewPaneDown,
    SplitRight,
    SplitDown,
    MoveTabToNewWindow,
    MergeWindows,
    ToggleAssistant,
    MaximizePane,
    PenTabletMode,
    NewWhiteboard,
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum Origin {
    Toolbar,
    StatusBar,
    Menu,
    Keyboard,
    Platform,
    Agent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Composition {
    Note,
    Review,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Focus {
    pub document: Option<u64>,
    pub pdf: bool,
    pub whiteboard: bool,
    pub editable: bool,
    /// A new annotation may be made while the original PDF is being read.
    pub can_annotate: bool,
    pub has_selection: bool,
    /// Next and Previous Match can step now (`Viewer::can_step_match`).
    pub can_step_match: bool,
    pub has_path: bool,
    /// An annotation is selected in the document (M17).
    pub annotation: bool,
    /// The creation tool the next press on a page uses (M17).
    pub tool: Option<Action>,
    pub dirty: bool,
    pub undo: bool,
    pub redo: bool,
    pub composition: Option<Composition>,
    pub busy: bool,
    /// The file of this tab still opens, which a silent drive can make last.
    pub loading: bool,
    pub modal: bool,
    pub fullscreen: bool,
    pub continuous: bool,
    pub actual_size: bool,
    pub blocked_zoom_step: Option<Action>,
    pub fit_width: bool,
    pub fit_height: bool,
    pub equalize_widths: bool,
    pub hide_margins: bool,
    pub view_mode: ViewMode,
    pub right_to_left: bool,
    /// The hand tool pans instead of selecting text.
    pub hand: bool,
    /// Pages pair in rows (facing or facing with a single first page).
    pub facing: bool,
    /// A turn moves by the displayed row, including both pages of a spread.
    pub has_previous_page: bool,
    pub has_next_page: bool,
    /// The command the next dragged area is for.
    pub area: Option<Action>,
    /// Tabs in this window, and other windows: what a move or merge needs.
    pub tabs: usize,
    pub can_reopen_closed_tab: bool,
    pub other_windows: usize,
    pub can_split: bool,
    pub can_maximize_pane: bool,
    pub pane_maximized: bool,
    pub assistant_enabled: bool,
    pub assistant_open: bool,
    pub pen_tablet_mode: bool,
    /// A tab of this window is moving.
    pub moving: bool,
    pub back: bool,
    pub forward: bool,
    pub sidebar: bool,
    pub annotations_open: bool,
    /// A Save of this document runs, perhaps from a linked view; editing goes on.
    pub saving: bool,
    pub save_failed: bool,
    /// Plain Save opens Save As even when clean (unplaced document or opened picture).
    pub save_needs_name: bool,
    pub recognizing: bool,
    /// What runs here now, for the control that starts it (`Viewer::working`).
    pub working: Option<Action>,
    /// The text review is open (A25).
    pub review: bool,
    /// The scan cleanup workspace stands in for the pages (A22): reader commands wait.
    pub scan: bool,
    /// One export or print job is running in this view.
    pub exporting: bool,
    pub exporting_docx: bool,
    /// The page the document opens on, zero-based, `None` for the default; `None` outside when the
    /// catalog could not read it (M18).
    pub opening: Option<Option<u32>>,
    /// The current page, zero-based.
    pub here: u32,
    /// The document's page labels can be edited (M18).
    pub labels: bool,
    /// Target pages for page commands (selected in the rail, or the right-clicked targets) and total pages.
    pub target_pages: usize,
    pub total_pages: usize,
}

#[derive(Clone, Copy)]
pub struct State {
    pub target: Option<u64>,
    pub enabled: bool,
    /// It runs: its control stays pressed, and another press does nothing, or turns a switch off.
    pub working: bool,
    pub visible: bool,
    pub selected: bool,
    /// The command has an on and an off state; the others only run.
    pub toggles: bool,
}

impl Action {
    /// Plain words a search also finds this command by.
    pub fn search_terms(self, strings: &super::catalog::Strings) -> String {
        match self {
            Self::Reader(Command::ScanCleanup) => strings.text("scanCleanup.button").to_owned(),
            Self::Reader(Command::Ocr) => {
                format!("OCR {}", strings.text("toolbar.recognitionSearchTerms"))
            }
            Self::Reader(Command::ToggleTextReview) => strings.text("textReview.title").to_owned(),
            Self::Reader(Command::ExportDocx) => "Word DOCX".to_owned(),
            // The name the narrow sheet gives this row.
            Self::Reader(Command::ToggleSidebar) => {
                strings.text("mobile.pagesAndBookmarks").to_owned()
            }
            _ => String::new(),
        }
    }

    pub fn descriptor(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Reader(command) => command.descriptor(),
            Self::FirstPage => (
                "first-page",
                "pageDropdown.firstPage",
                "ph:caret-double-left",
            ),
            Self::LastPage => (
                "last-page",
                "pageDropdown.lastPage",
                "ph:caret-double-right",
            ),
            Self::PreviousPage => (
                "previous-page",
                "pageDropdown.previousPage",
                "ph:arrow-left",
            ),
            Self::NextPage => ("next-page", "pageDropdown.nextPage", "ph:arrow-right"),
            Self::ZoomOut => ("zoom-out", "zoom.zoomOut", "ph:magnifying-glass-minus"),
            Self::RotateLeft => (
                "rotate-ccw",
                "menu.rotateViewCounterclockwise",
                "ph:arrow-counter-clockwise",
            ),
            Self::RotateRight => (
                "rotate-cw",
                "menu.rotateViewClockwise",
                "ph:arrow-clockwise",
            ),
            Self::ViewModeSingle => ("view-mode-single", "zoom.singlePage", "ph:file"),
            Self::ViewModeFacing => ("view-mode-facing", "zoom.facingPages", "ph:book-open"),
            Self::ViewModeFacingFirstSingle => (
                "view-mode-facing-first-single",
                "zoom.facingWithFirstSingle",
                "ph:book-open",
            ),
            Self::RightToLeftPages => (
                "right-to-left-pages",
                "zoom.rightToLeftPages",
                "ph:book-open",
            ),
            Self::EqualizePageWidths => (
                "equalize-page-widths",
                "zoom.equalizePageWidths",
                "ph:arrows-out-line-horizontal",
            ),
            Self::HideMargins => (
                "hide-margins",
                "zoom.hideMargins",
                "ph:arrows-out-line-horizontal",
            ),
            Self::Highlight => ("highlight", "annotations.highlight", "ph:highlighter"),
            Self::DeleteAnnotation => ("delete-annotation", "annotations.delete", "ph:trash"),
            Self::Underline => ("underline", "annotations.underline", "ph:text-underline"),
            Self::StrikeOut => (
                "strikethrough",
                "annotations.strikethrough",
                "ph:text-strikethrough",
            ),
            Self::Squiggly => ("squiggly", "annotations.squiggly", "ph:wave-sine"),
            Self::TextBox => ("text-box", "annotations.text", "ph:text-t"),
            Self::Draw => ("draw", "annotations.draw", "ph:pen-nib"),
            Self::Rectangle => ("rectangle", "annotations.rectangle", "ph:rectangle"),
            Self::Circle => ("circle", "annotations.circle", "ph:circle"),
            Self::Line => ("line", "annotations.line", "ph:line-segment"),
            Self::Arrow => ("arrow", "annotations.arrow", "ph:arrow-up-right"),
            Self::Image => ("image", "annotations.imageLabel", "ph:image"),
            Self::PasteImage => (
                "paste-image",
                "menu.pasteImageFromClipboard",
                "ph:clipboard-text",
            ),
            Self::Close => ("close", "tabs.closeTab", "ph:x"),
            Self::CloseWindow => ("close-window", "menu.closeWindow", "ph:x"),
            Self::Menu => ("menu", "toolbar.appMenu", "ph:list"),
            Self::SearchCommands => (
                "search-commands",
                "menu.searchCommands",
                "ph:magnifying-glass",
            ),
            Self::ClearRecent => ("clear-recent", "emptyState.clearHistory", "ph:trash"),
            Self::Copy => ("copy", "menu.copy", "ph:copy"),
            Self::CopyAsParagraphs => ("copy-as-paragraphs", "textReview.paragraphs", "ph:copy"),
            Self::CopyPath => ("copy-path", "tabs.copyPath", "ph:copy"),
            Self::SelectAll => ("select-all", "menu.selectAll", "ph:selection-all"),
            Self::Find => ("search", "menu.find", "ph:magnifying-glass"),
            Self::Edit => ("edit", "sidebar.annotations", "ph:pencil-simple"),
            Self::ZoomToArea => ("zoom-to-area", "zoom.zoomToArea", "ph:selection-plus"),
            Self::SelectDrawings => (
                "select-drawings",
                "annotations.selectDrawings",
                "ph:selection",
            ),
            Self::RotatePagesClockwise => {
                ("rotate-pages-cw", "pageOps.rotateCw", "ph:arrow-clockwise")
            }
            Self::RotatePagesCounterclockwise => (
                "rotate-pages-ccw",
                "pageOps.rotateCcw",
                "ph:arrow-counter-clockwise",
            ),
            Self::DeletePages => ("delete-pages", "pageOps.deletePages", "ph:trash"),
            Self::ExportPdf => ("export-pdf", "print.exportPdf", "ph:file-pdf"),
            Self::ExportImages => ("export-images", "menu.exportImages", "ph:images"),
            Self::ExportTiff => (
                "export-multi-page-tiff",
                "menu.exportMultiPageTiff",
                "ph:images",
            ),
            Self::ConvertDjvu => ("convert-djvu", "menu.convertToPdf", "ph:file-pdf"),
            Self::ExtractPages => ("extract-pages", "pageOps.extractPages", "ph:export"),
            Self::InsertPagesBefore => (
                "insert-pages-before",
                "pageOps.insertBefore",
                "ph:file-plus",
            ),
            Self::InsertPagesAfter => ("insert-pages-after", "pageOps.insertAfter", "ph:file-plus"),
            Self::InsertBlankPage => (
                "insert-blank-page",
                "pageOps.insertBlankPage",
                "ph:file-plus",
            ),
            Self::AddWhiteboardPage => (
                "add-whiteboard-page",
                "annotations.addWhiteboardPage",
                "ph:plus",
            ),
            Self::MovePagesUp => ("move-pages-up", "pageOps.movePagesUp", "ph:arrow-up"),
            Self::MovePagesDown => ("move-pages-down", "pageOps.movePagesDown", "ph:arrow-down"),
            Self::EqualizePageSizes => (
                "equalize-page-sizes",
                "menu.equalizePageSizes",
                "ph:arrows-out-line-horizontal",
            ),
            Self::SplitPages => (
                "split-pages",
                "menu.splitPages",
                "ph:square-split-horizontal",
            ),
            Self::CombinePages => ("combine-pages", "menu.combineTwoPages", "ph:files"),
            Self::NumberPages => ("number-pages", "pageNumbering.numberPages", "ph:hash"),
            Self::SetOpeningPage => ("set-opening-page", "pageOps.setOpeningPage", "ph:book-open"),
            Self::ResetOpeningPage => (
                "reset-opening-page",
                "pageOps.resetOpeningPage",
                "ph:arrow-u-up-left",
            ),
            Self::RepairAndSave => ("repair-and-save", "menu.repairAndSave", "ph:wrench"),
            Self::CombineFiles => ("combine-files", "menu.combineFiles", "ph:stack"),
            Self::TaskManager => ("task-manager", "menu.taskManager", "ph:gauge"),
            Self::NewTab => ("new-tab", "tabs.newTab", "ph:plus"),
            Self::ReopenClosedTab => (
                "reopen-closed-tab",
                "tabs.reopenClosedTab",
                "ph:arrow-counter-clockwise",
            ),
            Self::NextTab => ("next-tab", "menu.nextTab", "ph:arrow-right"),
            Self::PreviousTab => ("previous-tab", "menu.previousTab", "ph:arrow-left"),
            Self::NewPaneRight => (
                "new-pane-right",
                "menu.newPaneRight",
                "ph:square-split-horizontal",
            ),
            Self::NewPaneDown => (
                "new-pane-down",
                "menu.newPaneDown",
                "ph:square-split-vertical",
            ),
            Self::SplitRight => (
                "split-right",
                "menu.splitEditorRight",
                "ph:square-split-horizontal",
            ),
            Self::SplitDown => (
                "split-down",
                "menu.splitEditorDown",
                "ph:square-split-vertical",
            ),
            Self::MoveTabToNewWindow => (
                "move-tab-to-new-window",
                "menu.moveActiveTabToNewWindow",
                "ph:arrow-square-out",
            ),
            Self::MergeWindows => ("merge-window-into", "menu.mergeWindowInto", "ph:browsers"),
            Self::ToggleAssistant => ("toggle-assistant", "assistant.toggle", "ph:sparkle"),
            Self::MaximizePane => ("maximize-pane", "menu.maximizePane", "ph:arrows-out"),
            Self::PenTabletMode => ("pen-tablet-mode", "annotations.penTabletMode", "ph:pen-nib"),
            Self::NewWhiteboard => ("new-whiteboard", "menu.newWhiteboard", "ph:scribble"),
            Self::Quit => ("quit", "menu.quit", "ph:x"),
        }
    }

    pub fn hint(self) -> String {
        self.hint_for_platform(cfg!(target_os = "macos"))
    }

    /// Formats this action's keyboard shortcut using platform conventions:
    /// - macOS: `⌃⌥⇧⌘` order with no separators (e.g. `⇧⌘N`, `⌃⇧⇥`), matching
    ///   Stable's `app/constants/shortcuts.ts`.
    /// - Windows/Linux: `Ctrl+Alt+Shift+Key` with `+` separators (e.g. `Ctrl+Shift+N`).
    pub(crate) fn hint_for_platform(self, is_mac: bool) -> String {
        use Action::Reader;
        use Command::*;
        let mod_key = |shift: bool, key: &str| -> String {
            if is_mac {
                if shift {
                    format!("⇧⌘{key}")
                } else {
                    format!("⌘{key}")
                }
            } else if shift {
                format!("Ctrl+Shift+{key}")
            } else {
                format!("Ctrl+{key}")
            }
        };
        match self {
            Reader(NavigateBack) => {
                if is_mac {
                    "⌘[".into()
                } else {
                    "Alt+←".into()
                }
            }
            Reader(NavigateForward) => {
                if is_mac {
                    "⌘]".into()
                } else {
                    "Alt+→".into()
                }
            }
            Reader(ToggleSidebar) => mod_key(false, "B"),
            Action::NewTab => mod_key(false, "T"),
            Action::ReopenClosedTab => mod_key(true, "T"),
            Action::NewPaneRight => mod_key(false, "\\"),
            Action::NextTab => {
                if is_mac {
                    "⌃⇥".into()
                } else {
                    "Ctrl+Tab".into()
                }
            }
            Action::PreviousTab => {
                if is_mac {
                    "⌃⇧⇥".into()
                } else {
                    "Ctrl+Shift+Tab".into()
                }
            }
            Action::ToggleAssistant => mod_key(true, "A"),
            Action::MaximizePane => {
                if is_mac {
                    "⇧⌘↩".into()
                } else {
                    "Ctrl+Shift+Enter".into()
                }
            }
            Action::CloseWindow if !is_mac => mod_key(true, "W"),
            Action::PenTabletMode => mod_key(true, "D"),
            Action::NewWhiteboard => mod_key(true, "B"),
            Action::Quit => mod_key(false, "Q"),
            Reader(OpenFile) => mod_key(false, "O"),
            Reader(Print) => mod_key(false, "P"),
            Reader(PageNavigation) if is_mac => "⌥⌘G".into(),
            Reader(PageNavigation) => mod_key(false, "G"),
            Action::FirstPage => "Home".into(),
            Action::LastPage => "End".into(),
            Action::PreviousPage => "PageUp".into(),
            Action::NextPage => "PageDown".into(),
            Reader(Settings) => mod_key(false, ","),
            Reader(Fullscreen) if is_mac => "⌃⌘F".into(),
            Reader(Fullscreen) => "F11".into(),
            Reader(Save) => mod_key(false, "S"),
            Reader(SaveAs) => mod_key(true, "S"),
            Reader(QuickNote) => mod_key(true, "N"),
            Reader(ExportDocx) => mod_key(true, "E"),
            Reader(Undo) => mod_key(false, "Z"),
            Reader(Redo) => {
                if is_mac {
                    mod_key(true, "Z")
                } else {
                    mod_key(false, "Y")
                }
            }
            Reader(Zoom) => mod_key(false, "="),
            Action::ZoomOut => mod_key(false, "−"),
            Reader(ActualSize) => mod_key(false, "0"),
            Reader(FitWidth) => mod_key(false, "1"),
            Reader(FitHeight) => mod_key(false, "2"),
            Action::Close => mod_key(false, "W"),
            Action::Copy => mod_key(false, "C"),
            Action::CopyAsParagraphs => mod_key(true, "C"),
            Action::SelectAll => mod_key(false, "A"),
            Action::Find => mod_key(false, "F"),
            Action::Highlight => mod_key(true, "H"),
            Action::DeleteAnnotation => {
                if is_mac {
                    "⌫".into()
                } else {
                    "Del".into()
                }
            }
            Action::Image => mod_key(true, "I"),
            Action::PasteImage => mod_key(true, "V"),
            // `F10` opens the `≡` application menu (`Origin::Platform` / `Origin::Menu`);
            // `SearchCommands` (`Cmd/Ctrl+Shift+P`) opens the searchable `…` More tools menu.
            Action::Menu => "F10".into(),
            Action::SearchCommands => mod_key(true, "P"),
            _ => String::new(),
        }
    }

    /// What stays available while the scan cleanup workspace stands in for the pages: leaving it,
    /// the application, windows and tabs, and the zoom, which its preview answers.
    fn beside_scan(self) -> bool {
        use Action::*;
        use Command::*;
        matches!(
            self,
            Reader(ScanCleanup | OpenFile | Settings | Fullscreen | Zoom | ActualSize)
                | ZoomOut
                | Menu
                | SearchCommands
                | CopyPath
                | Close
                | CloseWindow
                | ClearRecent
                | NewTab
                | ReopenClosedTab
                | NextTab
                | PreviousTab
                | NewPaneRight
                | NewPaneDown
                | MoveTabToNewWindow
                | MergeWindows
                | MaximizePane
                | ToggleAssistant
                | PenTabletMode
                | NewWhiteboard
                | Quit
        )
    }

    /// What stays available while the file of the tab still opens: leaving the tab, or closing it.
    fn beside_open(self) -> bool {
        use Action::*;
        matches!(
            self,
            Close | CloseWindow | NewTab | ReopenClosedTab | NextTab | PreviousTab | Quit
        )
    }

    /// Commands that first commit an open note/label before running.
    /// Text fields handle their own keyboard Undo before document commands.
    pub fn finishes_note(self) -> bool {
        use Action::*;
        use Command::*;
        matches!(
            self,
            Reader(
                QuickNote
                    | Undo
                    | PageNavigation
                    | DragMode
                    | TextSelect
                    | ContinuousScroll
                    | ViewMode
                    | NavigateBack
                    | NavigateForward
                    | Print
                    | PrintCurrentPage
                    | ExportDocx
                    | OptimizePdfForInteraction
                    | Crop
                    | Ocr
                    | ToggleTextReview
                    | ScanCleanup
                    | CaptureRegion
            ) | FirstPage
                | LastPage
                | PreviousPage
                | NextPage
                | ViewModeSingle
                | ViewModeFacing
                | ViewModeFacingFirstSingle
                | RightToLeftPages
                | RotateLeft
                | RotateRight
                | Find
                | ZoomToArea
                | SelectDrawings
                | Highlight
                | Underline
                | StrikeOut
                | Squiggly
                | TextBox
                | Draw
                | Rectangle
                | Circle
                | Line
                | Arrow
                | Image
                | PasteImage
                | DeleteAnnotation
                | EqualizePageSizes
                | RotatePagesClockwise
                | RotatePagesCounterclockwise
                | DeletePages
                | ExtractPages
                | ExportPdf
                | ExportImages
                | ExportTiff
                | ConvertDjvu
                | InsertPagesBefore
                | InsertPagesAfter
                | InsertBlankPage
                | AddWhiteboardPage
                | MovePagesUp
                | MovePagesDown
                | SplitPages
                | CombinePages
                | NumberPages
                | SetOpeningPage
                | ResetOpeningPage
        )
    }

    /// Commands that first apply a picture being placed: those that need the page or the document.
    /// Looking around leaves it open. Save, Save As and Repair apply it through `keep_note_open_then`.
    pub fn applies_picture(self) -> bool {
        use Action::*;
        use Command::*;
        let looks_around = matches!(
            self,
            Reader(
                PageNavigation
                    | DragMode
                    | TextSelect
                    | ContinuousScroll
                    | ViewMode
                    | NavigateBack
                    | NavigateForward
            ) | FirstPage
                | LastPage
                | PreviousPage
                | NextPage
                | ViewModeSingle
                | ViewModeFacing
                | ViewModeFacingFirstSingle
                | RightToLeftPages
                | RotateLeft
                | RotateRight
                | Find
                | ZoomToArea
        );
        matches!(self, Reader(Redo)) || (self.finishes_note() && !looks_around)
    }

    pub fn state(self, focus: Focus) -> State {
        use Action::*;
        use Command::*;
        let open = focus.document.is_some();
        let composing = match focus.composition {
            Some(Composition::Note) => matches!(self, Reader(Redo) | Copy | SelectAll),
            Some(Composition::Review) => true,
            None => false,
        };
        let editing = focus.editable && !composing && !focus.saving;
        let annotating = (focus.editable || focus.can_annotate) && !composing && !focus.saving;
        let pressed = match self {
            Reader(Fullscreen) => Some(focus.fullscreen),
            Reader(ContinuousScroll) => Some(focus.continuous),
            Reader(ActualSize) => Some(focus.actual_size),
            Reader(FitWidth) => Some(focus.fit_width),
            Reader(FitHeight) => Some(focus.fit_height),
            Reader(DragMode) => Some(focus.hand && focus.tool.is_none() && focus.area.is_none()),
            Reader(TextSelect) => Some(!focus.hand && focus.tool.is_none() && focus.area.is_none()),
            Reader(ViewMode) => Some(focus.facing),
            ViewModeSingle => Some(focus.view_mode == crate::layout::ViewMode::Single),
            ViewModeFacing => Some(focus.view_mode == crate::layout::ViewMode::Facing),
            ViewModeFacingFirstSingle => {
                Some(focus.view_mode == crate::layout::ViewMode::FacingFirstSingle)
            }
            RightToLeftPages => Some(focus.right_to_left),
            EqualizePageWidths => Some(focus.equalize_widths),
            HideMargins => Some(focus.hide_margins),
            ZoomToArea | SelectDrawings => Some(focus.area == Some(self)),
            Reader(ToggleSidebar) => Some(focus.sidebar),
            Reader(ToggleTextReview) => Some(focus.review),
            Reader(ScanCleanup) => Some(focus.scan),
            MaximizePane => Some(focus.pane_maximized),
            ToggleAssistant => Some(focus.assistant_open),
            PenTabletMode => Some(focus.pen_tablet_mode),
            Edit => Some(focus.annotations_open),
            Reader(QuickNote) | Highlight | Underline | StrikeOut | Squiggly | TextBox | Draw
            | Rectangle | Circle | Line | Arrow => Some(focus.tool == Some(self)),
            _ => None,
        };
        let (visible, available) = match self {
            Reader(OpenFile | Settings) | Menu | SearchCommands => (true, true),
            // As in Stable, only a document enters it, and anything leaves it.
            Reader(Fullscreen) => (true, open || focus.fullscreen),
            Close | CloseWindow | ClearRecent => (true, true),
            // First and Last target physical pages, even within the current spread.
            FirstPage => (open, focus.here > 0 && !composing),
            LastPage => (
                open,
                (focus.here as usize) < focus.total_pages.saturating_sub(1) && !composing,
            ),
            PreviousPage => (open, focus.has_previous_page && !composing),
            NextPage => (open, focus.has_next_page && !composing),
            // Zoom changes the view without ending the note or editing its text.
            Reader(Zoom) | ZoomOut => (open, focus.blocked_zoom_step != Some(self)),
            Reader(ActualSize | FitWidth | FitHeight) | EqualizePageWidths | HideMargins => {
                (open, true)
            }
            Reader(ContinuousScroll | PageNavigation | DragMode | ViewMode | TextSelect)
            | ViewModeSingle
            | ViewModeFacing
            | ViewModeFacingFirstSingle
            | ZoomToArea
            | RotateLeft
            | RotateRight => (open, !composing),
            // A page alone in its row has no left or right neighbour.
            RightToLeftPages => (open, focus.facing && !composing),
            Reader(QuickNote) | Edit | Highlight | Underline | StrikeOut | Squiggly | TextBox
            | Draw | Rectangle | Circle | Line | Arrow | Image | PasteImage | SelectDrawings => {
                (focus.pdf, annotating)
            }
            DeleteAnnotation => (focus.pdf, annotating && focus.annotation),
            Copy | CopyAsParagraphs => (open, !composing && focus.has_selection),
            CopyPath => (open && focus.has_path, !focus.moving),
            SelectAll => (open, !composing),
            Find => (open, !composing),
            Reader(Undo) => (focus.pdf, annotating && focus.undo),
            Reader(Redo) => (focus.pdf, annotating && focus.redo),
            // An unsaved output can be published even when the reader's first open failed.
            Reader(SaveAs) if !open && focus.dirty => (true, !focus.saving),
            // C4 second review: Save As is enabled for a clean PDF as well as a dirty one.
            Reader(SaveAs) => (focus.pdf, editing && !focus.saving),
            Reader(Save) => (
                focus.pdf,
                editing
                    && (focus.dirty
                        || focus.save_failed
                        || focus.save_needs_name
                        || focus.recognizing)
                    && !focus.saving,
            ),
            // M18: a page operation joins the history and waits for a Save, OCR or another one.
            Reader(Crop) | EqualizePageSizes | SplitPages | InsertPagesBefore
            | InsertPagesAfter => (focus.pdf, editing && !focus.saving),
            RotatePagesClockwise | RotatePagesCounterclockwise => {
                (focus.pdf, editing && !focus.saving && focus.total_pages > 0)
            }
            DeletePages => (
                focus.pdf,
                editing && !focus.saving && (1..focus.total_pages).contains(&focus.target_pages),
            ),
            InsertBlankPage => (focus.pdf && !focus.whiteboard, editing && !focus.saving),
            AddWhiteboardPage => (focus.pdf && focus.whiteboard, editing),
            ExtractPages => (
                focus.pdf,
                editing && !focus.exporting && focus.total_pages > 0,
            ),
            // The page list's Alt+Up and Alt+Down; the menu leaves them out.
            MovePagesUp | MovePagesDown => (focus.pdf, editing && !focus.saving),
            NumberPages => (focus.pdf, editing && focus.labels),
            // Page 1 is the default: setting it is clearing (`setOpeningPage`).
            SetOpeningPage => (
                focus.pdf,
                editing
                    && focus.opening.is_some_and(|opening| {
                        opening != Some(focus.here) && !(focus.here == 0 && opening.is_none())
                    }),
            ),
            ResetOpeningPage => (focus.pdf, editing && matches!(focus.opening, Some(Some(_)))),
            // Unlike Save it runs on a clean document too (`canRepairSave`).
            RepairAndSave => (focus.pdf, editing && !focus.saving),
            // M18: neither needs a document open, as BASE's Combine page.
            CombineFiles | TaskManager => (true, true),
            // A14: the copy is made from the saved bytes, after a Save of any edits.
            Reader(OptimizePdfForInteraction) => (focus.pdf, editing && !focus.saving),
            Reader(NavigateBack) => (open, focus.back && !composing),
            Reader(NavigateForward) => (open, focus.forward && !composing),
            // A half without a document can still close the sidebar that stands beside it.
            Reader(ToggleSidebar) => (open || focus.sidebar, true),
            // A12 (M20): the result joins the document's history, so it needs an editable PDF.
            Reader(Ocr) => (focus.pdf, editing),
            Reader(ToggleTextReview) => (focus.pdf, (!composing || focus.review) && !focus.saving),
            Reader(CaptureRegion) => (focus.pdf, !composing && !focus.saving && !focus.exporting),
            Reader(ExportDocx) => (
                focus.pdf,
                !composing && !focus.saving && (!focus.exporting || focus.exporting_docx),
            ),
            ExportPdf => (focus.pdf, !composing && !focus.exporting && !focus.saving),
            CombinePages => (
                focus.pdf,
                ExportPdf.state(focus).enabled && focus.total_pages > 1,
            ),
            Reader(Print | PrintCurrentPage) | ExportImages | ExportTiff | ConvertDjvu => (
                open && (self != ConvertDjvu || !focus.pdf),
                !composing && !focus.exporting && !focus.saving,
            ),
            // A22 (M21): its output is a new document; the source stays as it is.
            Reader(ScanCleanup) => (focus.pdf, (!composing || focus.scan) && !focus.saving),
            NewTab | Quit | PenTabletMode | NewWhiteboard => (true, true),
            ReopenClosedTab => (true, focus.can_reopen_closed_tab),
            NextTab | PreviousTab => (true, focus.tabs > 1),
            NewPaneRight | NewPaneDown => (true, focus.can_split),
            SplitRight | SplitDown => (open, focus.can_split),
            ToggleAssistant => (
                focus.assistant_enabled,
                focus.assistant_enabled && (open || focus.assistant_open) && !composing,
            ),
            MaximizePane => (true, focus.can_maximize_pane || focus.pane_maximized),
            // Move needs another tab to leave behind (`canMoveActiveTabToNewWindow`).
            MoveTabToNewWindow => (true, focus.tabs > 1 && !focus.moving),
            MergeWindows => (true, focus.other_windows > 0 && !focus.moving),
        };
        // Every way to save is a Save to the Save button.
        let working = focus.working.is_some_and(|runs| {
            runs == self || self == Reader(Save) && matches!(runs, Reader(SaveAs) | RepairAndSave)
        });
        State {
            target: focus.document,
            visible,
            working,
            selected: pressed == Some(true),
            toggles: pressed.is_some(),
            enabled: visible
                && available
                // A switch can be turned off while it still works.
                && (!working || self == HideMargins)
                && !focus.modal
                && !focus.busy
                && (!focus.loading || self.beside_open())
                && (!focus.scan
                    || self.beside_scan()
                    || self == Reader(ToggleSidebar) && focus.sidebar),
        }
    }

    /// The single GPUI action that both menus and key bindings dispatch for this command.
    #[cfg(test)]
    pub fn gpui_action(self) -> Option<Box<dyn gpui::Action>> {
        let action: Box<dyn gpui::Action> = match self {
            Self::Reader(Command::OpenFile) => Box::new(Open),
            Self::Reader(Command::Settings) => Box::new(Preferences),
            Self::Reader(Command::Fullscreen) => Box::new(Fullscreen),
            Self::Reader(Command::Save) => Box::new(Save),
            Self::Reader(Command::SaveAs) => Box::new(SaveAs),
            Self::Reader(Command::Print) => Box::new(Print),
            Self::Reader(Command::PrintCurrentPage) => Box::new(PrintCurrentPage),
            Self::Reader(Command::ExportDocx) => Box::new(ExportDocx),
            Self::Reader(Command::OptimizePdfForInteraction) => Box::new(OptimizePdf),
            Self::Reader(Command::PageNavigation) => Box::new(PageNavigation),
            Self::Reader(Command::Zoom) => Box::new(ZoomIn),
            Self::Reader(Command::ActualSize) => Box::new(ActualSize),
            Self::Reader(Command::FitWidth) => Box::new(FitWidth),
            Self::Reader(Command::FitHeight) => Box::new(FitHeight),
            Self::Reader(Command::ContinuousScroll) => Box::new(ContinuousScroll),
            Self::Reader(Command::ViewMode) => Box::new(CycleViewMode),
            Self::Reader(Command::DragMode) => Box::new(DragMode),
            Self::Reader(Command::TextSelect) => Box::new(TextSelect),
            Self::Reader(Command::CaptureRegion) => Box::new(CaptureRegion),
            Self::Reader(Command::QuickNote) => Box::new(QuickNote),
            Self::Reader(Command::Undo) => Box::new(field::Undo),
            Self::Reader(Command::Redo) => Box::new(field::Redo),
            Self::Reader(Command::Crop) => Box::new(Crop),
            Self::Reader(Command::Ocr) => Box::new(Ocr),
            Self::Reader(Command::ToggleTextReview) => Box::new(ToggleTextReview),
            Self::Reader(Command::ScanCleanup) => Box::new(ScanCleanup),
            Self::Reader(Command::NavigateBack) => Box::new(NavigateBack),
            Self::Reader(Command::NavigateForward) => Box::new(NavigateForward),
            Self::Reader(Command::ToggleSidebar) => Box::new(ToggleSidebar),
            Self::FirstPage => Box::new(FirstPage),
            Self::LastPage => Box::new(LastPage),
            Self::PreviousPage => Box::new(PreviousPage),
            Self::NextPage => Box::new(NextPage),
            Self::ZoomOut => Box::new(ZoomOut),
            Self::RotateLeft => Box::new(RotateViewCounterclockwise),
            Self::RotateRight => Box::new(RotateViewClockwise),
            Self::ViewModeSingle => Box::new(ViewModeSingle),
            Self::ViewModeFacing => Box::new(ViewModeFacing),
            Self::ViewModeFacingFirstSingle => Box::new(ViewModeFacingFirstSingle),
            Self::RightToLeftPages => Box::new(RightToLeftPages),
            Self::EqualizePageWidths => Box::new(EqualizePageWidths),
            Self::HideMargins => Box::new(HideMargins),
            Self::Highlight => Box::new(Highlight),
            Self::Underline => Box::new(Underline),
            Self::StrikeOut => Box::new(StrikeOut),
            Self::Squiggly => Box::new(Squiggly),
            Self::TextBox => Box::new(TextBox),
            Self::Draw => Box::new(Draw),
            Self::Rectangle => Box::new(Rectangle),
            Self::Circle => Box::new(Circle),
            Self::Line => Box::new(Line),
            Self::Arrow => Box::new(Arrow),
            Self::Image => Box::new(InsertImage),
            Self::PasteImage => Box::new(PasteImage),
            Self::DeleteAnnotation => Box::new(DeleteAnnotation),
            Self::Close => Box::new(Close),
            Self::CloseWindow => Box::new(CloseWindow),
            Self::Menu => Box::new(AppMenu),
            Self::SearchCommands => Box::new(SearchCommands),
            Self::ClearRecent => Box::new(ClearRecent),
            Self::Copy => Box::new(field::Copy),
            Self::CopyAsParagraphs => Box::new(CopyAsParagraphs),
            Self::CopyPath => Box::new(CopyPath),
            Self::SelectAll => Box::new(field::SelectAll),
            Self::Find => Box::new(Find),
            Self::Edit => Box::new(ToggleAnnotations),
            Self::ZoomToArea => Box::new(ZoomToArea),
            Self::SelectDrawings => Box::new(SelectDrawings),
            Self::RotatePagesClockwise => Box::new(RotatePagesClockwise),
            Self::RotatePagesCounterclockwise => Box::new(RotatePagesCounterclockwise),
            Self::DeletePages => Box::new(DeletePages),
            Self::ExtractPages => Box::new(ExtractPages),
            Self::ExportPdf => Box::new(ExportPdf),
            Self::ExportImages => Box::new(ExportImages),
            Self::ExportTiff => Box::new(ExportTiff),
            Self::ConvertDjvu => Box::new(ConvertDjvu),
            Self::InsertPagesBefore => Box::new(InsertPagesBefore),
            Self::InsertPagesAfter => Box::new(InsertPagesAfter),
            Self::InsertBlankPage => Box::new(InsertBlankPage),
            Self::AddWhiteboardPage => Box::new(AddWhiteboardPage),
            Self::EqualizePageSizes => Box::new(EqualizePageSizes),
            Self::SplitPages => Box::new(SplitPages),
            Self::CombinePages => Box::new(CombinePages),
            Self::NumberPages => Box::new(NumberPages),
            Self::SetOpeningPage => Box::new(SetOpeningPage),
            Self::ResetOpeningPage => Box::new(ResetOpeningPage),
            Self::RepairAndSave => Box::new(RepairAndSave),
            Self::CombineFiles => Box::new(CombineFiles),
            Self::TaskManager => Box::new(TaskManager),
            Self::NewTab => Box::new(NewTab),
            Self::ReopenClosedTab => Box::new(ReopenClosedTab),
            Self::NextTab => Box::new(NextTab),
            Self::PreviousTab => Box::new(PreviousTab),
            Self::NewPaneRight => Box::new(NewPaneRight),
            Self::NewPaneDown => Box::new(NewPaneDown),
            Self::SplitRight => Box::new(SplitRight),
            Self::SplitDown => Box::new(SplitDown),
            Self::MoveTabToNewWindow => Box::new(MoveTabToNewWindow),
            Self::MergeWindows => Box::new(MergeWindows),
            Self::ToggleAssistant => Box::new(ToggleAssistant),
            Self::MaximizePane => Box::new(MaximizePane),
            Self::PenTabletMode => Box::new(PenTabletMode),
            Self::NewWhiteboard => Box::new(NewWhiteboard),
            Self::Quit => Box::new(Quit),
            Self::MovePagesUp | Self::MovePagesDown => {
                return None;
            }
        };
        Some(action)
    }

    /// Maps any GPUI command action back to its `Action`: the in-window menus run a menu bar item
    /// as the reader's own command, and tests assert menu items and key bindings dispatch the
    /// exact same command.
    pub fn from_gpui_action(action: &dyn gpui::Action) -> Option<Self> {
        let any = action.as_any();
        if any.is::<Open>() {
            Some(Self::Reader(Command::OpenFile))
        } else if any.is::<Preferences>() {
            Some(Self::Reader(Command::Settings))
        } else if any.is::<Fullscreen>() {
            Some(Self::Reader(Command::Fullscreen))
        } else if any.is::<Save>() {
            Some(Self::Reader(Command::Save))
        } else if any.is::<SaveAs>() {
            Some(Self::Reader(Command::SaveAs))
        } else if any.is::<Print>() {
            Some(Self::Reader(Command::Print))
        } else if any.is::<PrintCurrentPage>() {
            Some(Self::Reader(Command::PrintCurrentPage))
        } else if any.is::<ExportDocx>() {
            Some(Self::Reader(Command::ExportDocx))
        } else if any.is::<OptimizePdf>() {
            Some(Self::Reader(Command::OptimizePdfForInteraction))
        } else if any.is::<PageNavigation>() {
            Some(Self::Reader(Command::PageNavigation))
        } else if any.is::<ZoomIn>() {
            Some(Self::Reader(Command::Zoom))
        } else if any.is::<ActualSize>() {
            Some(Self::Reader(Command::ActualSize))
        } else if any.is::<FitWidth>() {
            Some(Self::Reader(Command::FitWidth))
        } else if any.is::<FitHeight>() {
            Some(Self::Reader(Command::FitHeight))
        } else if any.is::<ContinuousScroll>() {
            Some(Self::Reader(Command::ContinuousScroll))
        } else if any.is::<CycleViewMode>() {
            Some(Self::Reader(Command::ViewMode))
        } else if any.is::<DragMode>() {
            Some(Self::Reader(Command::DragMode))
        } else if any.is::<TextSelect>() {
            Some(Self::Reader(Command::TextSelect))
        } else if any.is::<CaptureRegion>() {
            Some(Self::Reader(Command::CaptureRegion))
        } else if any.is::<QuickNote>() {
            Some(Self::Reader(Command::QuickNote))
        } else if any.is::<field::Undo>() {
            Some(Self::Reader(Command::Undo))
        } else if any.is::<field::Redo>() {
            Some(Self::Reader(Command::Redo))
        } else if any.is::<Crop>() {
            Some(Self::Reader(Command::Crop))
        } else if any.is::<Ocr>() {
            Some(Self::Reader(Command::Ocr))
        } else if any.is::<ToggleTextReview>() {
            Some(Self::Reader(Command::ToggleTextReview))
        } else if any.is::<ScanCleanup>() {
            Some(Self::Reader(Command::ScanCleanup))
        } else if any.is::<NavigateBack>() {
            Some(Self::Reader(Command::NavigateBack))
        } else if any.is::<NavigateForward>() {
            Some(Self::Reader(Command::NavigateForward))
        } else if any.is::<ToggleSidebar>() {
            Some(Self::Reader(Command::ToggleSidebar))
        } else if any.is::<FirstPage>() {
            Some(Self::FirstPage)
        } else if any.is::<LastPage>() {
            Some(Self::LastPage)
        } else if any.is::<PreviousPage>() {
            Some(Self::PreviousPage)
        } else if any.is::<NextPage>() {
            Some(Self::NextPage)
        } else if any.is::<ZoomOut>() {
            Some(Self::ZoomOut)
        } else if any.is::<RotateViewCounterclockwise>() {
            Some(Self::RotateLeft)
        } else if any.is::<RotateViewClockwise>() {
            Some(Self::RotateRight)
        } else if any.is::<ViewModeSingle>() {
            Some(Self::ViewModeSingle)
        } else if any.is::<ViewModeFacing>() {
            Some(Self::ViewModeFacing)
        } else if any.is::<ViewModeFacingFirstSingle>() {
            Some(Self::ViewModeFacingFirstSingle)
        } else if any.is::<RightToLeftPages>() {
            Some(Self::RightToLeftPages)
        } else if any.is::<EqualizePageWidths>() {
            Some(Self::EqualizePageWidths)
        } else if any.is::<HideMargins>() {
            Some(Self::HideMargins)
        } else if any.is::<Highlight>() {
            Some(Self::Highlight)
        } else if any.is::<Underline>() {
            Some(Self::Underline)
        } else if any.is::<StrikeOut>() {
            Some(Self::StrikeOut)
        } else if any.is::<Squiggly>() {
            Some(Self::Squiggly)
        } else if any.is::<TextBox>() {
            Some(Self::TextBox)
        } else if any.is::<Draw>() {
            Some(Self::Draw)
        } else if any.is::<Rectangle>() {
            Some(Self::Rectangle)
        } else if any.is::<Circle>() {
            Some(Self::Circle)
        } else if any.is::<Line>() {
            Some(Self::Line)
        } else if any.is::<Arrow>() {
            Some(Self::Arrow)
        } else if any.is::<InsertImage>() {
            Some(Self::Image)
        } else if any.is::<PasteImage>() {
            Some(Self::PasteImage)
        } else if any.is::<DeleteAnnotation>() {
            Some(Self::DeleteAnnotation)
        } else if any.is::<Close>() {
            Some(Self::Close)
        } else if any.is::<CloseWindow>() {
            Some(Self::CloseWindow)
        } else if any.is::<AppMenu>() {
            Some(Self::Menu)
        } else if any.is::<SearchCommands>() {
            Some(Self::SearchCommands)
        } else if any.is::<ClearRecent>() {
            Some(Self::ClearRecent)
        } else if any.is::<field::Copy>() {
            Some(Self::Copy)
        } else if any.is::<CopyAsParagraphs>() {
            Some(Self::CopyAsParagraphs)
        } else if any.is::<CopyPath>() {
            Some(Self::CopyPath)
        } else if any.is::<field::SelectAll>() {
            Some(Self::SelectAll)
        } else if any.is::<Find>() {
            Some(Self::Find)
        } else if any.is::<ToggleAnnotations>() {
            Some(Self::Edit)
        } else if any.is::<ZoomToArea>() {
            Some(Self::ZoomToArea)
        } else if any.is::<SelectDrawings>() {
            Some(Self::SelectDrawings)
        } else if any.is::<RotatePagesClockwise>() {
            Some(Self::RotatePagesClockwise)
        } else if any.is::<RotatePagesCounterclockwise>() {
            Some(Self::RotatePagesCounterclockwise)
        } else if any.is::<DeletePages>() {
            Some(Self::DeletePages)
        } else if any.is::<ExtractPages>() {
            Some(Self::ExtractPages)
        } else if any.is::<ExportPdf>() {
            Some(Self::ExportPdf)
        } else if any.is::<ExportImages>() {
            Some(Self::ExportImages)
        } else if any.is::<ExportTiff>() {
            Some(Self::ExportTiff)
        } else if any.is::<ConvertDjvu>() {
            Some(Self::ConvertDjvu)
        } else if any.is::<InsertPagesBefore>() {
            Some(Self::InsertPagesBefore)
        } else if any.is::<InsertPagesAfter>() {
            Some(Self::InsertPagesAfter)
        } else if any.is::<InsertBlankPage>() {
            Some(Self::InsertBlankPage)
        } else if any.is::<AddWhiteboardPage>() {
            Some(Self::AddWhiteboardPage)
        } else if any.is::<EqualizePageSizes>() {
            Some(Self::EqualizePageSizes)
        } else if any.is::<SplitPages>() {
            Some(Self::SplitPages)
        } else if any.is::<CombinePages>() {
            Some(Self::CombinePages)
        } else if any.is::<NumberPages>() {
            Some(Self::NumberPages)
        } else if any.is::<SetOpeningPage>() {
            Some(Self::SetOpeningPage)
        } else if any.is::<ResetOpeningPage>() {
            Some(Self::ResetOpeningPage)
        } else if any.is::<RepairAndSave>() {
            Some(Self::RepairAndSave)
        } else if any.is::<CombineFiles>() {
            Some(Self::CombineFiles)
        } else if any.is::<TaskManager>() {
            Some(Self::TaskManager)
        } else if any.is::<NewTab>() {
            Some(Self::NewTab)
        } else if any.is::<ReopenClosedTab>() {
            Some(Self::ReopenClosedTab)
        } else if any.is::<NextTab>() {
            Some(Self::NextTab)
        } else if any.is::<PreviousTab>() {
            Some(Self::PreviousTab)
        } else if any.is::<NewPaneRight>() {
            Some(Self::NewPaneRight)
        } else if any.is::<NewPaneDown>() {
            Some(Self::NewPaneDown)
        } else if any.is::<SplitRight>() {
            Some(Self::SplitRight)
        } else if any.is::<SplitDown>() {
            Some(Self::SplitDown)
        } else if any.is::<MoveTabToNewWindow>() {
            Some(Self::MoveTabToNewWindow)
        } else if any.is::<MergeWindows>() {
            Some(Self::MergeWindows)
        } else if any.is::<ToggleAssistant>() {
            Some(Self::ToggleAssistant)
        } else if any.is::<MaximizePane>() {
            Some(Self::MaximizePane)
        } else if any.is::<PenTabletMode>() {
            Some(Self::PenTabletMode)
        } else if any.is::<NewWhiteboard>() {
            Some(Self::NewWhiteboard)
        } else if any.is::<Quit>() {
            Some(Self::Quit)
        } else {
            None
        }
    }
}

// Stable's document-first shortcut order (`app/constants/shortcuts.ts`),
// followed by the remaining desktop shortcuts in binding order.
const SHORTCUT_ORDER: &[&str] = &[
    "toolbar.openPdf",
    "toolbar.save",
    "toolbar.saveAs",
    "documentSourceSidebar.searchPlaceholder",
    "menu.searchCommands",
    "toolbar.navigateBack",
    "toolbar.navigateForward",
    "zoom.fitWidth",
    "zoom.fitHeight",
    "zoom.zoomIn",
    "zoom.zoomOut",
    "zoom.actualSize",
    "menu.cut",
    "menu.copy",
    "textReview.paragraphs",
    "menu.paste",
    "menu.selectAll",
    "menu.maximizePane",
    "annotations.penTabletMode",
    "menu.newWhiteboard",
    "toolbar.print",
    "menu.goToPage",
    "toolbar.undo",
    "toolbar.redo",
    "toolbar.exportDocx",
    "annotations.createNotes",
    "toolbar.toggleSidebar",
    "search.nextMatch",
    "search.previousMatch",
];

/// Settings' shortcut reference, read from the live keymap so it cannot drift
/// from what the keys do: each command's label key and its primary keys, in
/// binding order, deduplicated by command rather than by label.
pub(crate) fn shortcut_reference(cx: &App) -> Vec<(&'static str, Vec<String>)> {
    let mac = cfg!(target_os = "macos");
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let mut seen: Vec<std::any::TypeId> = Vec::new();
    let mut rows: Vec<(&'static str, Vec<String>)> = Vec::new();
    for binding in keymap.bindings() {
        if binding.meta() != Some(APP_BINDINGS_META) {
            continue;
        }
        let action = binding.action().as_any();
        let command_id = action.type_id();
        if seen.contains(&command_id) {
            continue;
        }
        // The text-aware Edit actions are named for what they do in a field.
        let label = if action.is::<field::Cut>() {
            "menu.cut"
        } else if action.is::<field::Copy>() {
            "menu.copy"
        } else if action.is::<field::Paste>() {
            "menu.paste"
        } else if action.is::<field::SelectAll>() {
            "menu.selectAll"
        } else if action.is::<Find>() {
            "documentSourceSidebar.searchPlaceholder"
        } else if action.is::<field::NextMatch>() {
            "search.nextMatch"
        } else if action.is::<field::PreviousMatch>() {
            "search.previousMatch"
        } else if action.is::<Minimize>() {
            "menu.minimizeWindow"
        } else if action.is::<Guide>() {
            "menu.guide"
        } else if let Some(command) = Action::from_gpui_action(binding.action()) {
            command.descriptor().1
        } else {
            continue;
        };
        let Some(stroke) = binding.keystrokes().first() else {
            continue;
        };
        seen.push(command_id);
        let modifiers = stroke.modifiers();
        let mut keys: Vec<String> = [
            (modifiers.control, if mac { "⌃" } else { "Ctrl" }),
            (modifiers.alt, if mac { "⌥" } else { "Alt" }),
            (modifiers.shift, if mac { "⇧" } else { "Shift" }),
            (modifiers.platform, if mac { "⌘" } else { "Super" }),
        ]
        .into_iter()
        .filter(|(held, _)| *held)
        .map(|(_, name)| name.to_owned())
        .collect();
        keys.push(match stroke.key() {
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "tab" => if mac { "⇥" } else { "Tab" }.to_owned(),
            "enter" => if mac { "↩" } else { "Enter" }.to_owned(),
            "-" => "−".to_owned(),
            key => {
                let mut chars = key.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        });
        rows.push((label, keys));
    }
    rows.sort_by_key(|(label, _)| {
        SHORTCUT_ORDER
            .iter()
            .position(|&candidate| candidate == *label)
            .unwrap_or(usize::MAX)
    });
    rows
}

/// Binds every application shortcut in GPUI's keymap (`Workspace` context) so
/// native menus display Stable's key equivalents and keyboard shortcuts take
/// the exact same action dispatch path as menus (C4, W31, W32).
///
/// Uses `use_key_equivalents = true` and rebinds on OS keyboard layout changes
/// so non-Latin layouts (such as Russian on Windows where `VK_OEM_COMMA` emits
/// Cyrillic `Б`, or macOS `Cmd+[`/`Cmd+]`) stay bound to the physical US key.
pub fn bind_keys(cx: &mut App) {
    install_key_bindings(cx);
    if !cx.has_global::<KeymapLayoutSubscription>() {
        cx.set_global(KeymapLayoutSubscription);
        cx.on_keyboard_layout_change(|cx| {
            install_key_bindings(cx);
            crate::shell::menus(cx);
        })
        .detach();
    }
}

fn load_binding(
    keys: &str,
    action: impl gpui::Action,
    context: Option<&str>,
    cx: &App,
) -> KeyBinding {
    let predicate = context
        .map(|ctx| Rc::new(KeyBindingContextPredicate::parse(ctx).expect("valid key context")));
    KeyBinding::load(keys, Box::new(action), predicate, true, None, cx)
        .expect("valid app keybinding")
        .with_meta(APP_BINDINGS_META)
}

fn install_key_bindings(cx: &mut App) {
    let kept: Vec<KeyBinding> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| binding.meta() != Some(APP_BINDINGS_META))
        .cloned()
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(kept);

    let context = Some("Workspace");
    macro_rules! secondary {
        ($key:literal) => {
            if cfg!(target_os = "macos") {
                concat!("cmd-", $key)
            } else {
                concat!("ctrl-", $key)
            }
        };
    }

    // Bind primary (displayed) shortcuts first: GPUI's macOS menu builder picks
    // the earliest matching binding for an action as its displayed key equivalent.
    let mut bindings = vec![
        // Before F11, so the macOS menu shows the system's fullscreen shortcut.
        #[cfg(target_os = "macos")]
        load_binding("cmd-ctrl-f", Fullscreen, context, cx),
        load_binding("ctrl-tab", NextTab, context, cx),
        load_binding("ctrl-shift-tab", PreviousTab, context, cx),
        load_binding(secondary!("b"), ToggleSidebar, context, cx),
        load_binding(secondary!("t"), NewTab, context, cx),
        load_binding(secondary!("shift-t"), ReopenClosedTab, context, cx),
        load_binding(secondary!("\\"), NewPaneRight, context, cx),
        load_binding(secondary!("q"), Quit, context, cx),
        load_binding("f11", Fullscreen, context, cx),
        // Before F3 / Shift+F3, so macOS menus and the shortcut reference show Cmd+G / Shift+Cmd+G.
        #[cfg(target_os = "macos")]
        load_binding("cmd-g", field::NextMatch, context, cx),
        #[cfg(target_os = "macos")]
        load_binding("cmd-shift-g", field::PreviousMatch, context, cx),
        load_binding("f3", field::NextMatch, context, cx),
        load_binding("shift-f3", field::PreviousMatch, context, cx),
        load_binding("f10", AppMenu, context, cx),
        load_binding(secondary!("o"), Open, context, cx),
        load_binding(secondary!("p"), Print, context, cx),
        #[cfg(target_os = "macos")]
        load_binding("cmd-alt-g", PageNavigation, context, cx),
        #[cfg(not(target_os = "macos"))]
        load_binding("ctrl-g", PageNavigation, context, cx),
        load_binding(secondary!(","), Preferences, context, cx),
        load_binding(secondary!("s"), Save, context, cx),
        load_binding(secondary!("shift-s"), SaveAs, context, cx),
        load_binding(secondary!("shift-h"), Highlight, context, cx),
        load_binding(secondary!("shift-n"), QuickNote, context, cx),
        load_binding(secondary!("shift-e"), ExportDocx, context, cx),
        load_binding(secondary!("shift-i"), InsertImage, context, cx),
        load_binding(secondary!("shift-v"), PasteImage, context, cx),
        load_binding(secondary!("f"), Find, context, cx),
        load_binding(secondary!("shift-p"), SearchCommands, context, cx),
        load_binding(secondary!("w"), Close, context, cx),
        load_binding(secondary!("m"), Minimize, context, cx),
        // Text-aware Edit shortcuts: bound here for document/viewer dispatch
        // when no `TextField` is focused; `field::install` binds them in
        // `TextField` and handles them first when a field has focus.
        load_binding(secondary!("c"), field::Copy, context, cx),
        load_binding(secondary!("shift-c"), CopyAsParagraphs, context, cx),
        load_binding(secondary!("x"), field::Cut, context, cx),
        load_binding(secondary!("v"), field::Paste, context, cx),
        load_binding(secondary!("a"), field::SelectAll, context, cx),
        load_binding(secondary!("z"), field::Undo, context, cx),
        // Zoom: `=` is first so menus show `Cmd+=` / `Ctrl+=` as in Stable;
        // `+` and `shift-=` also zoom in on layouts where `+` requires Shift.
        load_binding(secondary!("="), ZoomIn, context, cx),
        load_binding(secondary!("+"), ZoomIn, context, cx),
        load_binding(secondary!("shift-="), ZoomIn, context, cx),
        load_binding(secondary!("-"), ZoomOut, context, cx),
        load_binding(secondary!("0"), ActualSize, context, cx),
        load_binding(secondary!("1"), FitWidth, context, cx),
        load_binding(secondary!("2"), FitHeight, context, cx),
        // W32 shortcuts.
        load_binding(secondary!("shift-a"), ToggleAssistant, context, cx),
        load_binding(secondary!("shift-enter"), MaximizePane, context, cx),
        load_binding(secondary!("shift-d"), PenTabletMode, context, cx),
        load_binding(secondary!("shift-b"), NewWhiteboard, context, cx),
    ];

    #[cfg(target_os = "macos")]
    bindings.extend([
        load_binding("cmd-[", NavigateBack, context, cx),
        load_binding("cmd-]", NavigateForward, context, cx),
        load_binding("cmd-shift-z", field::Redo, context, cx),
        load_binding("cmd-h", Hide, context, cx),
        load_binding("cmd-alt-h", HideOthers, context, cx),
    ]);

    #[cfg(not(target_os = "macos"))]
    bindings.extend([
        load_binding("alt-left", NavigateBack, context, cx),
        load_binding("alt-right", NavigateForward, context, cx),
        // Ctrl+Y is the primary Redo accelerator off macOS (menu display);
        // Ctrl+Shift+Z and Ctrl+Shift+Y also redo, never Cmd+Y (`useTabsShellBindings.ts`).
        load_binding("ctrl-y", field::Redo, context, cx),
        load_binding("ctrl-shift-z", field::Redo, context, cx),
        load_binding("ctrl-shift-y", field::Redo, context, cx),
        load_binding("ctrl-shift-w", CloseWindow, context, cx),
        load_binding("f1", Guide, context, cx),
        // Preserve Alt+Left/Right for moving bookmarks out/in inside an editable bookmark tree.
        load_binding("alt-left", gpui::NoAction, Some("BookmarkTree"), cx),
        load_binding("alt-right", gpui::NoAction, Some("BookmarkTree"), cx),
    ]);

    cx.bind_keys(bindings);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_whiteboard_page_is_only_available_for_a_whiteboard_pdf() {
        let pdf = Focus {
            document: Some(1),
            pdf: true,
            editable: true,
            ..Default::default()
        };
        assert!(!Action::AddWhiteboardPage.state(pdf).visible);
        let board = Focus {
            whiteboard: true,
            ..pdf
        };
        assert!(Action::AddWhiteboardPage.state(board).enabled);
        assert!(
            !Action::AddWhiteboardPage
                .state(Focus {
                    busy: true,
                    ..board
                })
                .enabled
        );
        assert!(Action::InsertBlankPage.state(pdf).enabled);
        assert!(!Action::InsertBlankPage.state(board).visible);
        assert!(!Action::InsertBlankPage.state(board).enabled);
        assert!(
            !Action::InsertBlankPage
                .state(Focus { pdf: false, ..pdf })
                .visible
        );
    }

    #[test]
    fn page_turns_keep_their_places_at_the_edges_of_a_document() {
        use Action::{NextPage, PreviousPage};
        let first = Focus {
            document: Some(3),
            has_next_page: true,
            ..Focus::default()
        };
        let last = Focus {
            has_previous_page: true,
            has_next_page: false,
            ..first
        };
        for (edge, allowed, blocked) in [
            (first, NextPage, PreviousPage),
            (last, PreviousPage, NextPage),
        ] {
            assert!(allowed.state(edge).enabled);
            assert!(
                !allowed
                    .state(Focus {
                        composition: Some(Composition::Review),
                        ..edge
                    })
                    .enabled
            );
            assert!(blocked.state(edge).visible);
            assert!(!blocked.state(edge).enabled);
            assert!(!blocked.state(Focus::default()).visible);
        }
    }

    #[test]
    fn no_document_effect_without_a_target_and_no_mutations_in_a_field_or_dialog() {
        use Command::*;
        let empty = Focus::default();
        for &command in Command::ALL {
            let state = Action::Reader(command).state(empty);
            assert_eq!(state.enabled, matches!(command, Settings | OpenFile));
        }
        let pdf = Focus {
            document: Some(3),
            pdf: true,
            dirty: true,
            editable: true,
            undo: true,
            ..empty
        };
        let save = Action::Reader(Save);
        let old = save.state(pdf);
        assert!(old.enabled);
        assert_ne!(
            old.target,
            save.state(Focus {
                document: Some(5),
                ..pdf
            })
            .target
        );
        for state in [
            Focus { busy: true, ..pdf },
            Focus {
                loading: true,
                ..pdf
            },
            Focus {
                composition: Some(Composition::Review),
                ..pdf
            },
            Focus { modal: true, ..pdf },
            Focus {
                editable: false,
                ..pdf
            },
        ] {
            assert!(!save.state(state).enabled);
            assert!(!Action::Reader(Undo).state(state).enabled);
        }
        assert!(
            !save
                .state(Focus {
                    document: Some(1),
                    ..empty
                })
                .visible
        );
    }

    #[test]
    fn an_open_note_keeps_zoom_and_fit_available() {
        use Command::*;
        let draft = Focus {
            document: Some(3),
            composition: Some(Composition::Note),
            ..Focus::default()
        };
        let modal = Focus {
            modal: true,
            ..draft
        };
        let busy = Focus {
            busy: true,
            ..draft
        };
        for action in [
            Action::Reader(Zoom),
            Action::ZoomOut,
            Action::Reader(ActualSize),
            Action::Reader(FitWidth),
            Action::Reader(FitHeight),
        ] {
            assert!(action.state(draft).enabled, "{}", action.descriptor().0);
            assert!(!action.state(modal).enabled);
            assert!(!action.state(busy).enabled);
        }
    }

    #[test]
    fn save_as_is_enabled_for_a_clean_pdf_while_save_requires_dirty() {
        use Command::*;
        let clean_pdf = Focus {
            document: Some(7),
            pdf: true,
            editable: true,
            dirty: false,
            saving: false,
            ..Focus::default()
        };
        assert!(!Action::Reader(Save).state(clean_pdf).enabled);
        assert!(
            Action::Reader(Save)
                .state(Focus {
                    save_failed: true,
                    ..clean_pdf
                })
                .enabled,
            "Save stays enabled for retry after a failed save even if dirty cleared (C5)"
        );
        assert!(Action::Reader(SaveAs).state(clean_pdf).enabled);
        assert!(
            !Action::Reader(SaveAs)
                .state(Focus {
                    saving: true,
                    ..clean_pdf
                })
                .enabled
        );
        assert!(
            !Action::Reader(SaveAs)
                .state(Focus {
                    pdf: false,
                    ..clean_pdf
                })
                .enabled
        );
    }

    #[test]
    fn the_page_order_can_be_switched_only_where_pages_stand_in_pairs() {
        let focus = |facing| Focus {
            document: Some(7),
            facing,
            right_to_left: facing,
            ..Focus::default()
        };
        let pairs = Action::RightToLeftPages.state(focus(true));
        assert!(pairs.enabled && pairs.selected);
        let single = Action::RightToLeftPages.state(focus(false));
        assert!(!single.enabled && !single.selected);
    }

    #[test]
    fn saving_disables_only_conflicting_commands_and_keeps_reading_working() {
        use Action::*;
        use Command::*;
        let saving_pdf = Focus {
            document: Some(7),
            pdf: true,
            editable: true,
            can_annotate: true,
            dirty: true,
            undo: true,
            redo: true,
            back: true,
            forward: true,
            here: 1,
            total_pages: 3,
            has_previous_page: true,
            has_next_page: true,
            has_selection: true,
            has_path: true,
            annotation: true,
            labels: true,
            saving: true,
            busy: false,
            ..Focus::default()
        };

        // Conflicting commands must be disabled during a save.
        for conflicting in [
            Reader(Save),
            Reader(SaveAs),
            RepairAndSave,
            Reader(OptimizePdfForInteraction),
            Reader(Print),
            Reader(PrintCurrentPage),
            ExportPdf,
            ExportImages,
            ExportTiff,
            Reader(ExportDocx),
            Reader(CaptureRegion),
            Reader(Crop),
            RotatePagesClockwise,
            RotatePagesCounterclockwise,
            DeletePages,
            InsertPagesBefore,
            InsertPagesAfter,
            InsertBlankPage,
            AddWhiteboardPage,
            MovePagesUp,
            MovePagesDown,
            ExtractPages,
            NumberPages,
            Reader(Ocr),
            Reader(ToggleTextReview),
            Reader(ScanCleanup),
            Reader(QuickNote),
            Edit,
            Highlight,
            Underline,
            StrikeOut,
            Squiggly,
            TextBox,
            Draw,
            Rectangle,
            Circle,
            Line,
            Arrow,
            Image,
            PasteImage,
            DeleteAnnotation,
            Reader(Undo),
            Reader(Redo),
        ] {
            assert!(
                !conflicting.state(saving_pdf).enabled,
                "{conflicting:?} must be disabled while saving"
            );
        }

        // Non-conflicting navigation, zoom, sidebar, search and fullscreen commands keep working.
        for non_conflicting in [
            FirstPage,
            LastPage,
            PreviousPage,
            NextPage,
            Reader(PageNavigation),
            Reader(NavigateBack),
            Reader(NavigateForward),
            Reader(Zoom),
            ZoomOut,
            Reader(ActualSize),
            Reader(FitWidth),
            Reader(FitHeight),
            Reader(ContinuousScroll),
            EqualizePageWidths,
            HideMargins,
            Reader(ViewMode),
            ViewModeSingle,
            ViewModeFacing,
            ViewModeFacingFirstSingle,
            ZoomToArea,
            RotateLeft,
            RotateRight,
            Reader(DragMode),
            Reader(TextSelect),
            Copy,
            CopyAsParagraphs,
            SelectAll,
            Reader(ToggleSidebar),
            Find,
            Reader(Fullscreen),
            Reader(Settings),
            Reader(OpenFile),
            Menu,
            SearchCommands,
        ] {
            assert!(
                non_conflicting.state(saving_pdf).enabled,
                "{non_conflicting:?} must stay enabled while saving"
            );
        }
    }

    #[test]
    fn every_appendix_a_command_roundtrips_through_its_gpui_action() {
        for &command in Command::ALL {
            let expected = Action::Reader(command);
            let gpui_action = expected
                .gpui_action()
                .unwrap_or_else(|| panic!("missing GPUI action for {command:?}"));
            assert_eq!(
                Action::from_gpui_action(gpui_action.as_ref()),
                Some(expected),
                "roundtrip mismatch for {command:?}"
            );
        }
    }

    #[gpui::test]
    fn keymap_bindings_match_actions_and_isolate_altgr_and_bookmark_tree(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{KeyContext, Keystroke};
        cx.update(|cx| {
            crate::field::install(cx);
            bind_keys(cx);
            let workspace = [KeyContext::parse("Workspace").unwrap()];
            let resolve = |keys: &'static str, context: &[KeyContext]| -> Option<Action> {
                let stroke = Keystroke::parse(keys).unwrap();
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[stroke], context);
                bindings
                    .last()
                    .and_then(|binding| Action::from_gpui_action(binding.action()))
            };
            macro_rules! secondary {
                ($key:literal) => {
                    if cfg!(target_os = "macos") {
                        concat!("cmd-", $key)
                    } else {
                        concat!("ctrl-", $key)
                    }
                };
            }
            let cases: &[(&'static str, Action)] = &[
                (secondary!("o"), Action::Reader(Command::OpenFile)),
                (secondary!("s"), Action::Reader(Command::Save)),
                (secondary!("shift-s"), Action::Reader(Command::SaveAs)),
                (secondary!("p"), Action::Reader(Command::Print)),
                (
                    if cfg!(target_os = "macos") {
                        "cmd-alt-g"
                    } else {
                        "ctrl-g"
                    },
                    Action::Reader(Command::PageNavigation),
                ),
                (secondary!(","), Action::Reader(Command::Settings)),
                (secondary!("b"), Action::Reader(Command::ToggleSidebar)),
                (secondary!("f"), Action::Find),
                (secondary!("shift-p"), Action::SearchCommands),
                (secondary!("w"), Action::Close),
                (secondary!("t"), Action::NewTab),
                (secondary!("shift-t"), Action::ReopenClosedTab),
                ("ctrl-tab", Action::NextTab),
                ("ctrl-shift-tab", Action::PreviousTab),
                (secondary!("\\"), Action::NewPaneRight),
                (secondary!("q"), Action::Quit),
                ("f11", Action::Reader(Command::Fullscreen)),
                ("f10", Action::Menu),
                (secondary!("z"), Action::Reader(Command::Undo)),
                (
                    if cfg!(target_os = "macos") {
                        "cmd-shift-z"
                    } else {
                        "ctrl-y"
                    },
                    Action::Reader(Command::Redo),
                ),
                (secondary!("shift-z"), Action::Reader(Command::Redo)),
                (
                    if cfg!(target_os = "macos") {
                        "cmd-shift-z"
                    } else {
                        "ctrl-shift-y"
                    },
                    Action::Reader(Command::Redo),
                ),
                (secondary!("="), Action::Reader(Command::Zoom)),
                (secondary!("+"), Action::Reader(Command::Zoom)),
                (secondary!("-"), Action::ZoomOut),
                (secondary!("0"), Action::Reader(Command::ActualSize)),
                (secondary!("1"), Action::Reader(Command::FitWidth)),
                (secondary!("2"), Action::Reader(Command::FitHeight)),
                (secondary!("shift-e"), Action::Reader(Command::ExportDocx)),
                (secondary!("shift-i"), Action::Image),
                (secondary!("shift-v"), Action::PasteImage),
                (secondary!("c"), Action::Copy),
                (secondary!("shift-c"), Action::CopyAsParagraphs),
                (secondary!("a"), Action::SelectAll),
                (secondary!("shift-h"), Action::Highlight),
                (secondary!("shift-n"), Action::Reader(Command::QuickNote)),
                // W32 shortcuts.
                (secondary!("shift-a"), Action::ToggleAssistant),
                (secondary!("shift-enter"), Action::MaximizePane),
                (secondary!("shift-d"), Action::PenTabletMode),
                (secondary!("shift-b"), Action::NewWhiteboard),
            ];
            for (keys, expected) in [
                ("f3", &field::NextMatch as &dyn gpui::Action),
                ("shift-f3", &field::PreviousMatch),
                (secondary!("m"), &Minimize),
            ] {
                let stroke = Keystroke::parse(keys).unwrap();
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[stroke], &workspace);
                assert_eq!(bindings.len(), 1, "{keys} is bound once");
                assert!(bindings[0].action().partial_eq(expected), "{keys}");
            }
            if cfg!(target_os = "macos") {
                for (keys, expected) in [
                    ("cmd-g", &field::NextMatch as &dyn gpui::Action),
                    ("cmd-shift-g", &field::PreviousMatch),
                ] {
                    let stroke = Keystroke::parse(keys).unwrap();
                    let (bindings, _) = cx
                        .key_bindings()
                        .borrow()
                        .bindings_for_input(&[stroke], &workspace);
                    assert_eq!(bindings.len(), 1, "{keys} is bound once");
                    assert!(bindings[0].action().partial_eq(expected), "{keys}");
                }
                assert_eq!(
                    resolve("cmd-ctrl-f", &workspace),
                    Some(Action::Reader(Command::Fullscreen))
                );
            }
            for &(keys, expected) in cases {
                assert_eq!(
                    resolve(keys, &workspace),
                    Some(expected),
                    "binding for {keys}"
                );
                // Menu action and keybinding resolve to the exact same command.
                let menu_action = expected.gpui_action().unwrap();
                assert_eq!(
                    Action::from_gpui_action(menu_action.as_ref()),
                    Some(expected)
                );
            }
            // Primary+V binds text paste (`field::Paste`), not PDF-only `PasteImage`.
            let paste_stroke = Keystroke::parse(secondary!("v")).unwrap();
            let (paste_bindings, _) = cx
                .key_bindings()
                .borrow()
                .bindings_for_input(&[paste_stroke], &workspace);
            assert!(
                paste_bindings
                    .last()
                    .is_some_and(|binding| binding.action().as_any().is::<field::Paste>()),
                "primary+v must bind field::Paste"
            );

            if cfg!(target_os = "macos") {
                assert_eq!(
                    resolve("cmd-[", &workspace),
                    Some(Action::Reader(Command::NavigateBack))
                );
                assert_eq!(
                    resolve("cmd-]", &workspace),
                    Some(Action::Reader(Command::NavigateForward))
                );
                // Cmd+Y must never trigger Redo on macOS (`useTabsShellBindings.ts`).
                assert_eq!(resolve("cmd-y", &workspace), None);
            } else {
                assert_eq!(
                    resolve("alt-left", &workspace),
                    Some(Action::Reader(Command::NavigateBack))
                );
                assert_eq!(
                    resolve("alt-right", &workspace),
                    Some(Action::Reader(Command::NavigateForward))
                );
                assert_eq!(
                    resolve("ctrl-shift-w", &workspace),
                    Some(Action::CloseWindow)
                );
                // AltGr (Ctrl+Alt) must not match Alt+Left/Right.
                assert_eq!(resolve("ctrl-alt-left", &workspace), None);
                assert_eq!(resolve("ctrl-alt-right", &workspace), None);
                // BookmarkTree reserves Alt+Left/Right for moving bookmarks out/in.
                let bookmark_tree = [
                    KeyContext::parse("Workspace").unwrap(),
                    KeyContext::parse("BookmarkTree").unwrap(),
                ];
                assert_eq!(resolve("alt-left", &bookmark_tree), None);
                assert_eq!(resolve("alt-right", &bookmark_tree), None);
            }
        });
    }

    #[gpui::test]
    fn russian_layout_physical_keys_dispatch_the_same_commands(cx: &mut gpui::TestAppContext) {
        use gpui::{KeyContext, Keystroke, Modifiers};
        cx.update(|cx| {
            bind_keys(cx);
            let workspace = [KeyContext::parse("Workspace").unwrap()];
            let primary = if cfg!(target_os = "macos") {
                Modifiers::command()
            } else {
                Modifiers::control()
            };
            // On Russian layouts, GPUI's platform key mappers set `key` to the
            // physical Latin key (`guess_ascii` on Linux, `always_use_command_layout`
            // on macOS, VK code on Windows) while `key_char` carries Cyrillic.
            for (physical, cyrillic, expected) in [
                ("o", "щ", Action::Reader(Command::OpenFile)),
                ("s", "ы", Action::Reader(Command::Save)),
                ("f", "а", Action::Find),
                ("b", "и", Action::Reader(Command::ToggleSidebar)),
                ("w", "ц", Action::Close),
                ("t", "е", Action::NewTab),
                ("z", "я", Action::Reader(Command::Undo)),
                ("p", "з", Action::Reader(Command::Print)),
            ] {
                let stroke = Keystroke {
                    modifiers: primary,
                    key: physical.into(),
                    key_char: Some(cyrillic.into()),
                };
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[stroke], &workspace);
                let resolved = bindings
                    .last()
                    .and_then(|binding| Action::from_gpui_action(binding.action()));
                assert_eq!(
                    resolved,
                    Some(expected),
                    "Russian physical key {physical} ({cyrillic})"
                );
            }
            // Physical G ("п") on Russian layout: Cmd+G / Shift+Cmd+G step matches
            // and Option+Cmd+G opens Go to Page on macOS; Ctrl+G opens Go to Page elsewhere.
            if cfg!(target_os = "macos") {
                for (modifiers, expected) in [
                    (primary, &field::NextMatch as &dyn gpui::Action),
                    (
                        Modifiers {
                            platform: true,
                            shift: true,
                            ..Default::default()
                        },
                        &field::PreviousMatch,
                    ),
                    (
                        Modifiers {
                            platform: true,
                            alt: true,
                            ..Default::default()
                        },
                        &PageNavigation,
                    ),
                ] {
                    let stroke = Keystroke {
                        modifiers,
                        key: "g".into(),
                        key_char: Some("п".into()),
                    };
                    let (bindings, _) = cx
                        .key_bindings()
                        .borrow()
                        .bindings_for_input(&[stroke], &workspace);
                    assert!(
                        bindings
                            .last()
                            .is_some_and(|binding| binding.action().partial_eq(expected)),
                        "Russian physical key g (п) with {modifiers:?}"
                    );
                }
            } else {
                let stroke = Keystroke {
                    modifiers: primary,
                    key: "g".into(),
                    key_char: Some("п".into()),
                };
                let (bindings, _) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&[stroke], &workspace);
                let resolved = bindings
                    .last()
                    .and_then(|binding| Action::from_gpui_action(binding.action()));
                assert_eq!(
                    resolved,
                    Some(Action::Reader(Command::PageNavigation)),
                    "Russian physical key g (п)"
                );
            }
        });
    }

    #[gpui::test]
    fn rebinding_on_layout_change_replaces_app_bindings_without_duplicates(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            // Add a foreign binding that must survive rebinding.
            cx.bind_keys([KeyBinding::new("escape", AppMenu, Some("Dialog"))]);
            bind_keys(cx);
            let count_after_first = cx.key_bindings().borrow().bindings().count();
            let app_count_first = cx
                .key_bindings()
                .borrow()
                .bindings()
                .filter(|b| b.meta() == Some(APP_BINDINGS_META))
                .count();
            assert!(app_count_first >= 35);

            // Calling `install_key_bindings` again (as on OS layout change)
            // replaces the app bindings in place without growing the table.
            install_key_bindings(cx);
            assert_eq!(
                cx.key_bindings().borrow().bindings().count(),
                count_after_first
            );
            assert!(
                cx.key_bindings()
                    .borrow()
                    .bindings()
                    .any(|b| b.meta().is_none()),
                "foreign bindings must be preserved across layout rebinds"
            );
        });
    }

    #[test]
    fn zoom_area_and_annotation_tool_clear_text_select_and_hand_selection() {
        let base = Focus {
            document: Some(1),
            pdf: true,
            editable: true,
            ..Focus::default()
        };

        // Default text-select mode: TextSelect selected, DragMode not.
        assert!(Action::Reader(Command::TextSelect).state(base).selected);
        assert!(!Action::Reader(Command::DragMode).state(base).selected);

        // Annotation tool active: neither TextSelect nor DragMode is selected.
        let annotating = Focus {
            tool: Some(Action::Highlight),
            ..base
        };
        assert!(
            !Action::Reader(Command::TextSelect)
                .state(annotating)
                .selected
        );
        assert!(!Action::Reader(Command::DragMode).state(annotating).selected);
        assert!(Action::Highlight.state(annotating).selected);

        // Zoom to Area active (whether hand was off or on): neither TextSelect nor DragMode is selected.
        for hand in [false, true] {
            let zoom_area = Focus {
                hand,
                area: Some(Action::ZoomToArea),
                ..base
            };
            assert!(Action::ZoomToArea.state(zoom_area).selected);
            assert!(
                !Action::Reader(Command::TextSelect)
                    .state(zoom_area)
                    .selected,
                "TextSelect must not look selected while Zoom to Area is active (hand={hand})"
            );
            assert!(
                !Action::Reader(Command::DragMode).state(zoom_area).selected,
                "Hand must not look selected while Zoom to Area is active (hand={hand})"
            );
        }
    }

    fn all_actions() -> Vec<Action> {
        use Action::*;
        let mut actions: Vec<Action> = Command::ALL.iter().copied().map(Reader).collect();
        let others = [
            FirstPage,
            LastPage,
            PreviousPage,
            NextPage,
            ZoomOut,
            RotateLeft,
            RotateRight,
            ViewModeSingle,
            ViewModeFacing,
            ViewModeFacingFirstSingle,
            RightToLeftPages,
            EqualizePageWidths,
            HideMargins,
            Highlight,
            Underline,
            StrikeOut,
            Squiggly,
            TextBox,
            Draw,
            Rectangle,
            Circle,
            Line,
            Arrow,
            Image,
            PasteImage,
            DeleteAnnotation,
            Close,
            CloseWindow,
            Menu,
            SearchCommands,
            ClearRecent,
            Copy,
            CopyAsParagraphs,
            CopyPath,
            SelectAll,
            Find,
            Edit,
            ZoomToArea,
            SelectDrawings,
            RotatePagesClockwise,
            RotatePagesCounterclockwise,
            DeletePages,
            ExtractPages,
            ExportPdf,
            ExportImages,
            ExportTiff,
            ConvertDjvu,
            InsertPagesBefore,
            InsertPagesAfter,
            InsertBlankPage,
            AddWhiteboardPage,
            MovePagesUp,
            MovePagesDown,
            EqualizePageSizes,
            SplitPages,
            CombinePages,
            NumberPages,
            SetOpeningPage,
            ResetOpeningPage,
            RepairAndSave,
            CombineFiles,
            TaskManager,
            NewTab,
            ReopenClosedTab,
            NextTab,
            PreviousTab,
            NewPaneRight,
            NewPaneDown,
            SplitRight,
            SplitDown,
            MoveTabToNewWindow,
            MergeWindows,
            ToggleAssistant,
            MaximizePane,
            PenTabletMode,
            NewWhiteboard,
            Quit,
        ];
        // Compile-time exhaustiveness guard: adding a new Action variant requires listing it above.
        for &action in &others {
            match action {
                Reader(_)
                | FirstPage
                | LastPage
                | PreviousPage
                | NextPage
                | ZoomOut
                | RotateLeft
                | RotateRight
                | ViewModeSingle
                | ViewModeFacing
                | ViewModeFacingFirstSingle
                | RightToLeftPages
                | EqualizePageWidths
                | HideMargins
                | Highlight
                | Underline
                | StrikeOut
                | Squiggly
                | TextBox
                | Draw
                | Rectangle
                | Circle
                | Line
                | Arrow
                | Image
                | PasteImage
                | DeleteAnnotation
                | Close
                | CloseWindow
                | Menu
                | SearchCommands
                | ClearRecent
                | Copy
                | CopyAsParagraphs
                | CopyPath
                | SelectAll
                | Find
                | Edit
                | ZoomToArea
                | SelectDrawings
                | RotatePagesClockwise
                | RotatePagesCounterclockwise
                | DeletePages
                | ExtractPages
                | ExportPdf
                | ExportImages
                | ExportTiff
                | ConvertDjvu
                | InsertPagesBefore
                | InsertPagesAfter
                | InsertBlankPage
                | AddWhiteboardPage
                | MovePagesUp
                | MovePagesDown
                | EqualizePageSizes
                | SplitPages
                | CombinePages
                | NumberPages
                | SetOpeningPage
                | ResetOpeningPage
                | RepairAndSave
                | CombineFiles
                | TaskManager
                | NewTab
                | ReopenClosedTab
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
                | PenTabletMode
                | NewWhiteboard
                | Quit => {}
            }
        }
        actions.extend(others);
        actions
    }

    #[test]
    fn no_two_commands_share_a_label_key_or_localized_text() {
        use std::collections::HashMap;
        let actions = all_actions();
        let mut by_key: HashMap<&'static str, Action> = HashMap::new();
        for &action in &actions {
            let (_, key, _) = action.descriptor();
            if let Some(previous) = by_key.insert(key, action) {
                panic!("commands {previous:?} and {action:?} share label key {key:?}");
            }
        }
        assert_eq!(Action::Find.descriptor().1, "menu.find");
        assert_eq!(
            Action::Reader(Command::PageNavigation).descriptor().1,
            "menu.goToPage"
        );
        assert_eq!(Action::Close.descriptor().1, "tabs.closeTab");
        assert_eq!(Action::CloseWindow.descriptor().1, "menu.closeWindow");
        assert_eq!(Action::NextTab.descriptor().1, "menu.nextTab");
        assert_eq!(Action::PreviousTab.descriptor().1, "menu.previousTab");
        assert_eq!(Action::MovePagesUp.descriptor().1, "pageOps.movePagesUp");
        assert_eq!(
            Action::MovePagesDown.descriptor().1,
            "pageOps.movePagesDown"
        );

        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = crate::shell::catalog::Strings::new(index);
            let mut by_text: HashMap<&str, Action> = HashMap::new();
            for &action in &actions {
                let (_, key, _) = action.descriptor();
                let label = strings.text(key);
                assert!(
                    label != key && !label.trim().is_empty(),
                    "{code} missing translation for {action:?} ({key})"
                );
                if let Some(previous) = by_text.insert(label, action) {
                    panic!(
                        "{code}: commands {previous:?} and {action:?} share localized label {label:?}"
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn shortcut_reference_lists_every_bound_shortcut_once_by_command(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::any::TypeId;
        use std::collections::HashSet;

        cx.update(|cx| {
            crate::field::install(cx);
            bind_keys(cx);
            let rows = shortcut_reference(cx);
            assert_eq!(
                rows.iter()
                    .take(SHORTCUT_ORDER.len())
                    .map(|(label, _)| *label)
                    .collect::<Vec<_>>(),
                SHORTCUT_ORDER,
                "each ordered shortcut must appear, in order",
            );

            // Count distinct bound app commands (excluding macOS OS hide items and NoAction).
            let mut expected_commands: HashSet<TypeId> = HashSet::new();
            for binding in cx.key_bindings().borrow().bindings() {
                if binding.meta() != Some(APP_BINDINGS_META) {
                    continue;
                }
                let action = binding.action().as_any();
                if action.is::<Hide>() || action.is::<HideOthers>() || action.is::<gpui::NoAction>()
                {
                    continue;
                }
                expected_commands.insert(action.type_id());
            }

            assert_eq!(
                rows.len(),
                expected_commands.len(),
                "shortcut_reference must list every distinct bound command once"
            );

            let find_keys = |key: &str| {
                rows.iter()
                    .find(|(label, _)| *label == key)
                    .map(|(_, keys)| keys.join("+"))
            };
            let primary = if cfg!(target_os = "macos") {
                "⌘"
            } else {
                "Ctrl"
            };
            let ctrl = if cfg!(target_os = "macos") {
                "⌃"
            } else {
                "Ctrl"
            };
            let tab = if cfg!(target_os = "macos") {
                "⇥"
            } else {
                "Tab"
            };
            let shift = if cfg!(target_os = "macos") {
                "⇧"
            } else {
                "Shift"
            };

            assert_eq!(find_keys("tabs.newTab"), Some(format!("{primary}+T")));
            assert_eq!(find_keys("menu.nextTab"), Some(format!("{ctrl}+{tab}")));
            assert_eq!(
                find_keys("menu.previousTab"),
                Some(format!("{ctrl}+{shift}+{tab}"))
            );
            assert_eq!(find_keys("tabs.closeTab"), Some(format!("{primary}+W")));
            assert_eq!(
                find_keys("documentSourceSidebar.searchPlaceholder"),
                Some(format!("{primary}+F"))
            );
            assert_eq!(
                find_keys("menu.searchCommands"),
                Some(if cfg!(target_os = "macos") {
                    format!("{shift}+{primary}+P")
                } else {
                    format!("{primary}+{shift}+P")
                })
            );
            assert_eq!(find_keys("zoom.actualSize"), Some(format!("{primary}+0")));
            if cfg!(target_os = "macos") {
                assert_eq!(find_keys("menu.goToPage"), Some("⌥+⌘+G".to_owned()));
                assert_eq!(find_keys("search.nextMatch"), Some("⌘+G".to_owned()));
                assert_eq!(find_keys("search.previousMatch"), Some("⇧+⌘+G".to_owned()));
            } else {
                assert_eq!(find_keys("menu.goToPage"), Some(format!("{primary}+G")));
                assert_eq!(find_keys("search.nextMatch"), Some("F3".to_owned()));
                assert_eq!(
                    find_keys("search.previousMatch"),
                    Some(format!("{shift}+F3"))
                );
                assert_eq!(
                    find_keys("menu.closeWindow"),
                    Some(format!("{primary}+{shift}+W"))
                );
                assert_eq!(find_keys("menu.guide"), Some("F1".to_owned()));
            }
        });
    }

    #[test]
    fn go_to_page_hint_uses_option_cmd_g_on_macos_and_ctrl_g_elsewhere() {
        assert_eq!(
            Action::Reader(Command::PageNavigation).hint_for_platform(true),
            "⌥⌘G"
        );
        assert_eq!(
            Action::Reader(Command::PageNavigation).hint_for_platform(false),
            "Ctrl+G"
        );
    }

    #[test]
    fn assistant_toggle_uses_sparkle_tooltip_pressed_state_and_document_availability() {
        assert_eq!(
            Action::ToggleAssistant.descriptor(),
            ("toggle-assistant", "assistant.toggle", "ph:sparkle")
        );
        assert_eq!(
            Action::Reader(Command::QuickNote).descriptor().2,
            "ph:chat-circle-dots"
        );

        let disabled = Focus::default();
        assert!(!Action::ToggleAssistant.state(disabled).visible);
        assert!(!Action::ToggleAssistant.state(disabled).enabled);

        // Start page (no open document): visible and disabled, matching Stable's AssistantToolbarToggle.
        let start_page = Focus {
            assistant_enabled: true,
            ..Focus::default()
        };
        let start_state = Action::ToggleAssistant.state(start_page);
        assert!(start_state.visible);
        assert!(!start_state.enabled);
        assert!(!start_state.selected);

        // Document open, panel closed: visible, enabled, not pressed.
        let doc_closed = Focus {
            document: Some(1),
            pdf: true,
            assistant_enabled: true,
            assistant_open: false,
            ..Focus::default()
        };
        let closed_state = Action::ToggleAssistant.state(doc_closed);
        assert!(closed_state.visible);
        assert!(closed_state.enabled);
        assert!(!closed_state.selected);

        // Document open, panel open: visible, enabled, pressed.
        let doc_open = Focus {
            assistant_open: true,
            ..doc_closed
        };
        let open_state = Action::ToggleAssistant.state(doc_open);
        assert!(open_state.visible);
        assert!(open_state.enabled);
        assert!(open_state.selected);
    }

    #[test]
    fn no_two_reader_toolbar_commands_share_an_icon() {
        use Action::Reader;
        use Command::*;
        use std::collections::HashMap;

        // Every distinct command/trigger rendered in the reader toolbar (`viewport/controls/view.rs`)
        // paired with the exact icon that `controls/view.rs` draws (descriptor icon or override).
        let toolbar_icons: [(&str, &str); 26] = [
            ("toggle-sidebar", Reader(ToggleSidebar).descriptor().2),
            ("find", Action::Find.descriptor().2),
            ("save", Reader(Save).descriptor().2),
            ("print", Reader(Print).descriptor().2),
            ("undo", Reader(Undo).descriptor().2),
            ("redo", Reader(Redo).descriptor().2),
            ("navigate-back", Reader(NavigateBack).descriptor().2),
            ("navigate-forward", Reader(NavigateForward).descriptor().2),
            ("first-page", Action::FirstPage.descriptor().2),
            ("previous-page", "ph:caret-left"),
            ("next-page", "ph:caret-right"),
            ("last-page", Action::LastPage.descriptor().2),
            ("zoom-out", "ph:minus"),
            ("zoom-in", "ph:plus"),
            ("fit-width", Reader(FitWidth).descriptor().2),
            ("fit-height", Reader(FitHeight).descriptor().2),
            ("continuous-scroll", Reader(ContinuousScroll).descriptor().2),
            ("drag-mode", Reader(DragMode).descriptor().2),
            ("text-select", "ph:cursor-text"),
            ("quick-note", Reader(QuickNote).descriptor().2),
            ("toolbar-annotate", "ph:pen-nib"),
            ("toolbar-scan-ocr", crate::shell::icons::SCAN_TEXT),
            ("fullscreen", Reader(Fullscreen).descriptor().2),
            ("toggle-assistant", Action::ToggleAssistant.descriptor().2),
            ("settings", Reader(Settings).descriptor().2),
            ("more-tools", "ph:dots-three"),
        ];

        let mut seen: HashMap<&str, &str> = HashMap::new();
        for (command, icon) in toolbar_icons {
            assert!(!icon.is_empty(), "toolbar command {command} has empty icon");
            assert!(
                crate::shell::icons::svg(icon).is_some(),
                "toolbar command {command} icon {icon} must be registered"
            );
            if let Some(previous) = seen.insert(icon, command) {
                panic!(
                    "reader toolbar commands `{previous}` and `{command}` must not share icon `{icon}`"
                );
            }
        }
    }

    /// Every command that stays on keeps a registered thin outline icon (no filled or bold swap).
    #[test]
    fn every_command_that_stays_on_has_an_icon_for_it() {
        use crate::shell::icons;
        let open = Focus {
            document: Some(1),
            pdf: true,
            ..Focus::default()
        };
        let toggles: Vec<_> = all_actions()
            .into_iter()
            .filter(|action| action.state(open).toggles)
            .collect();
        assert!(toggles.len() > 10);
        for action in toggles {
            let (id, _, icon) = action.descriptor();
            assert!(
                !icon.ends_with("-fill") && !icon.ends_with("-bold"),
                "{id}: {icon}"
            );
            assert!(icons::svg(icon).is_some(), "{id}: {icon}");
        }
    }
}
