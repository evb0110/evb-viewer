//! One snapshot drives menus, key dispatch, accessible actions and buttons.
//! The interpreter recomputes it before execution; labels never identify a target.
use super::catalog::Command;
use gpui::KeyDownEvent;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Reader(Command),
    PreviousPage,
    NextPage,
    ZoomOut,
    RotateLeft,
    RotateRight,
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
    Menu,
    OpenRecent,
    ClearRecent,
    Copy,
    CopyPath,
    /// Selects the text of the pages in view (M16).
    SelectAll,
    /// Opens the sidebar on its search field (M16).
    Find,
    Edit,
    /// Arms one drag that zooms to the dragged area (#2510).
    ZoomToArea,
    // Page operations (M18) on the page list's selection, else the current page.
    RotatePagesClockwise,
    RotatePagesCounterclockwise,
    DeletePages,
    ExtractPages,
    ExportImages,
    ExportTiff,
    ConvertDjvu,
    InsertPagesBefore,
    InsertPagesAfter,
    /// Moves the selected pages one place up or down (the page list's keyboard move).
    MovePagesUp,
    MovePagesDown,
    /// Printed page labels for the selection, a range or every page (M18).
    NumberPages,
    /// Makes the current page the one the document opens on, or the default again (M18).
    SetOpeningPage,
    ResetOpeningPage,
    /// Rebuilds the PDF's structure, validates it and saves it to its file (M18).
    RepairAndSave,
    /// Combine Files to PDF (M18): files and images into one new PDF.
    CombineFiles,
    // Workspace commands (M14): the window in front runs them.
    NewTab,
    NextTab,
    PreviousTab,
    NewPaneRight,
    NewPaneDown,
    SplitRight,
    SplitDown,
    MoveTabToNewWindow,
    MergeWindows,
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    Toolbar,
    Menu,
    Keyboard,
    Platform,
}

#[derive(Clone, Copy, Default)]
pub struct Focus {
    pub document: Option<u64>,
    pub pdf: bool,
    pub editable: bool,
    pub has_selection: bool,
    pub has_path: bool,
    /// An annotation is selected in the document (M17).
    pub annotation: bool,
    /// The creation tool the next press on a page uses (M17).
    pub tool: Option<Action>,
    pub dirty: bool,
    pub undo: bool,
    pub redo: bool,
    pub composing: bool,
    pub busy: bool,
    pub modal: bool,
    pub fullscreen: bool,
    pub continuous: bool,
    pub fit_width: bool,
    pub fit_height: bool,
    /// The hand tool pans instead of selecting text.
    pub hand: bool,
    /// Pages pair in rows (facing or facing with a single first page).
    pub facing: bool,
    /// A turn moves by the displayed row, including both pages of a spread.
    pub has_previous_page: bool,
    pub has_next_page: bool,
    pub zoom_area: bool,
    /// Tabs in this window, and other windows: what a move or merge needs.
    pub tabs: usize,
    pub other_windows: usize,
    pub can_split: bool,
    /// A tab of this window is moving.
    pub moving: bool,
    pub back: bool,
    pub forward: bool,
    pub sidebar: bool,
    /// A Save of this document runs, perhaps from a linked view; editing goes on.
    pub saving: bool,
    /// The text review is open (A25).
    pub review: bool,
    /// The scan cleanup workspace stands in for the pages (A22): reader commands wait.
    pub scan: bool,
    /// One export or print job is running in this view.
    pub exporting: bool,
    /// The page the document opens on, zero-based, `None` for the default; `None` outside when the
    /// catalog could not read it (M18).
    pub opening: Option<Option<u32>>,
    /// The current page, zero-based.
    pub here: u32,
    /// The document's page labels can be edited (M18).
    pub labels: bool,
}

#[derive(Clone, Copy)]
pub struct State {
    pub target: Option<u64>,
    pub enabled: bool,
    pub visible: bool,
    pub selected: bool,
}

impl Action {
    pub fn descriptor(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Reader(command) => command.descriptor(),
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
            Self::Draw => ("draw", "annotations.draw", "ph:scribble"),
            Self::Rectangle => ("rectangle", "annotations.rectangle", "ph:rectangle"),
            Self::Circle => ("circle", "annotations.circle", "ph:circle"),
            Self::Line => ("line", "annotations.line", "ph:line-segment"),
            Self::Arrow => ("arrow", "annotations.arrow", "ph:arrow-up-right"),
            Self::Image => ("image", "annotations.imageLabel", "ph:image"),
            Self::PasteImage => ("paste-image", "menu.pasteImageFromClipboard", ""),
            Self::Close => ("close", "common.close", "ph:x"),
            Self::Menu => ("menu", "toolbar.appMenu", "ph:list"),
            Self::OpenRecent => ("open-recent", "menu.openRecent", ""),
            Self::ClearRecent => ("clear-recent", "emptyState.clearHistory", ""),
            Self::Copy => ("copy", "menu.copy", "ph:copy"),
            Self::CopyPath => ("copy-path", "tabs.copyPath", "ph:copy"),
            Self::SelectAll => ("select-all", "menu.selectAll", ""),
            Self::Find => (
                "search",
                "documentSourceSidebar.searchPlaceholder",
                "ph:magnifying-glass",
            ),
            Self::Edit => ("edit", "toolbar.annotations", "ph:pencil-simple"),
            Self::ZoomToArea => ("zoom-to-area", "zoom.zoomToArea", "ph:selection-plus"),
            Self::RotatePagesClockwise => ("rotate-pages-cw", "pageOps.rotateCw", ""),
            Self::RotatePagesCounterclockwise => ("rotate-pages-ccw", "pageOps.rotateCcw", ""),
            Self::DeletePages => ("delete-pages", "pageOps.deletePages", ""),
            Self::ExportImages => ("export-images", "menu.exportImages", "ph:image"),
            Self::ExportTiff => ("export-multi-page-tiff", "menu.exportMultiPageTiff", ""),
            Self::ConvertDjvu => ("convert-djvu", "menu.convertToPdf", ""),
            Self::ExtractPages => ("extract-pages", "pageOps.extractPages", ""),
            Self::InsertPagesBefore => ("insert-pages-before", "pageOps.insertBefore", ""),
            Self::InsertPagesAfter => ("insert-pages-after", "pageOps.insertAfter", ""),
            Self::MovePagesUp => ("move-pages-up", "pageOps.movePages", ""),
            Self::MovePagesDown => ("move-pages-down", "pageOps.movePages", ""),
            Self::NumberPages => ("number-pages", "pageNumbering.numberPages", ""),
            Self::SetOpeningPage => ("set-opening-page", "pageOps.setOpeningPage", ""),
            Self::ResetOpeningPage => ("reset-opening-page", "pageOps.resetOpeningPage", ""),
            Self::RepairAndSave => ("repair-and-save", "menu.repairAndSave", ""),
            Self::CombineFiles => ("combine-files", "menu.combineFiles", ""),
            Self::NewTab => ("new-tab", "menu.newTab", "ph:plus"),
            Self::NextTab => ("next-tab", "menu.newTab", ""),
            Self::PreviousTab => ("previous-tab", "menu.newTab", ""),
            Self::NewPaneRight => ("new-pane-right", "menu.newPaneRight", ""),
            Self::NewPaneDown => ("new-pane-down", "menu.newPaneDown", ""),
            Self::SplitRight => ("split-right", "menu.splitEditorRight", ""),
            Self::SplitDown => ("split-down", "menu.splitEditorDown", ""),
            Self::MoveTabToNewWindow => (
                "move-tab-to-new-window",
                "menu.moveActiveTabToNewWindow",
                "",
            ),
            Self::MergeWindows => ("merge-window-into", "menu.mergeWindowInto", ""),
            Self::Quit => ("quit", "menu.quit", ""),
        }
    }

    pub fn hint(self) -> String {
        use Action::Reader;
        use Command::*;
        let prefix = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        let key = match self {
            Reader(NavigateBack) if cfg!(target_os = "macos") => "[",
            Reader(NavigateForward) if cfg!(target_os = "macos") => "]",
            Reader(NavigateBack) => return "Alt+←".into(),
            Reader(NavigateForward) => return "Alt+→".into(),
            Reader(ToggleSidebar) => "B",
            Action::NewTab => "T",
            Action::NewPaneRight => "\\",
            Action::NextTab => return "Ctrl+Tab".into(),
            Action::PreviousTab => return "Ctrl+Shift+Tab".into(),
            Action::Quit => "Q",
            Reader(OpenFile) => "O",
            Reader(Print) => "P",
            Reader(PageNavigation) => "G",
            Action::PreviousPage => return "PageUp".into(),
            Action::NextPage => return "PageDown".into(),
            Reader(Settings) => ",",
            Reader(Fullscreen) => return "F11".into(),
            Reader(Save) => "S",
            Reader(SaveAs) => "Shift+S",
            Reader(QuickNote) => "Shift+N",
            Reader(Undo) => "Z",
            Reader(Redo) => "Shift+Z",
            Reader(Zoom) => "+",
            Action::ZoomOut => "−",
            Reader(ActualSize) => "0",
            Reader(FitWidth) => "1",
            Reader(FitHeight) => "2",
            Action::Close => "W",
            Action::Copy => "C",
            Action::SelectAll => "A",
            Action::Find => "F",
            Action::Highlight => "Shift+H",
            Action::DeleteAnnotation => return "Del".into(),
            Action::Image => "Shift+I",
            Action::PasteImage => "Shift+V",
            Action::Menu => return "F10".into(),
            _ => return String::new(),
        };
        format!("{prefix}{key}")
    }

    /// What stays available while the scan cleanup workspace stands in for the pages: leaving it,
    /// the application, windows and tabs.
    fn beside_scan(self) -> bool {
        use Action::*;
        use Command::*;
        matches!(
            self,
            Reader(ScanCleanup | OpenFile | Settings | Fullscreen)
                | Menu
                | CopyPath
                | Close
                | OpenRecent
                | ClearRecent
                | NewTab
                | NextTab
                | PreviousTab
                | NewPaneRight
                | NewPaneDown
                | MoveTabToNewWindow
                | MergeWindows
                | Quit
        )
    }

    pub fn state(self, focus: Focus) -> State {
        use Action::*;
        use Command::*;
        let open = focus.document.is_some();
        let editing = focus.editable && !focus.composing;
        let selected = match self {
            Reader(Fullscreen) => focus.fullscreen,
            Reader(ContinuousScroll) => focus.continuous,
            Reader(FitWidth) => focus.fit_width,
            Reader(FitHeight) => focus.fit_height,
            Reader(DragMode) => focus.hand,
            Reader(TextSelect) => !focus.hand,
            Reader(ViewMode) => focus.facing,
            ZoomToArea => focus.zoom_area,
            Reader(ToggleSidebar) => focus.sidebar,
            Reader(ToggleTextReview) => focus.review,
            Reader(ScanCleanup) => focus.scan,
            Reader(QuickNote) | TextBox | Draw | Rectangle | Circle | Line | Arrow => {
                focus.tool == Some(self)
            }
            _ => false,
        };
        let (visible, available) = match self {
            Reader(OpenFile | Settings | Fullscreen) | Menu => (true, true),
            Close | OpenRecent | ClearRecent => (true, true),
            PreviousPage => (open, focus.has_previous_page && !focus.composing),
            NextPage => (open, focus.has_next_page && !focus.composing),
            // Zoom changes the view without ending the note or editing its text.
            Reader(Zoom | ActualSize | FitWidth | FitHeight) | ZoomOut => (open, true),
            Reader(ContinuousScroll | PageNavigation | DragMode | ViewMode | TextSelect)
            | ZoomToArea
            | RotateLeft
            | RotateRight => (open, !focus.composing),
            Reader(QuickNote) | Edit => (focus.pdf, editing),
            Highlight | Underline | StrikeOut | Squiggly => {
                (focus.pdf, editing && focus.has_selection)
            }
            TextBox | Draw | Rectangle | Circle | Line | Arrow | Image | PasteImage => {
                (focus.pdf, editing)
            }
            DeleteAnnotation => (focus.pdf, editing && focus.annotation),
            Copy => (open, !focus.composing && focus.has_selection),
            CopyPath => (open && focus.has_path, !focus.moving),
            SelectAll => (focus.pdf, !focus.composing),
            Find => (open, !focus.composing),
            Reader(Undo) => (focus.pdf, editing && focus.undo),
            Reader(Redo) => (focus.pdf, editing && focus.redo),
            // An unsaved output can be published even when the reader's first open failed.
            Reader(SaveAs) if !open && focus.dirty => (true, !focus.saving),
            Reader(Save | SaveAs) => (focus.pdf, editing && focus.dirty && !focus.saving),
            // M18: a page operation joins the history and waits for a Save, OCR or another one.
            Reader(Crop)
            | RotatePagesClockwise
            | RotatePagesCounterclockwise
            | DeletePages
            | InsertPagesBefore
            | InsertPagesAfter => (focus.pdf, editing && !focus.saving),
            ExtractPages => (focus.pdf, editing),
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
            CombineFiles => (true, true),
            // A14: the copy is made from the saved bytes, after a Save of any edits.
            Reader(OptimizePdfForInteraction) => (focus.pdf, editing && !focus.saving),
            Reader(NavigateBack) => (open, focus.back && !focus.composing),
            Reader(NavigateForward) => (open, focus.forward && !focus.composing),
            Reader(ToggleSidebar) => (open, true),
            // A12 (M20): the result joins the document's history, so it needs an editable PDF.
            Reader(Ocr) => (focus.pdf, editing),
            Reader(ToggleTextReview) => (focus.pdf, !focus.composing || focus.review),
            Reader(CaptureRegion) => (
                focus.pdf,
                !focus.composing && !focus.saving && !focus.exporting,
            ),
            Reader(ExportDocx) => (focus.pdf, !focus.composing && !focus.exporting),
            Reader(Print | PrintCurrentPage) | ExportImages | ExportTiff | ConvertDjvu => (
                open && (self != ConvertDjvu || !focus.pdf),
                !focus.composing && !focus.exporting && !focus.saving,
            ),
            // A22 (M21): its output is a new document; the source stays as it is.
            Reader(ScanCleanup) => (focus.pdf, !focus.composing || focus.scan),
            NewTab | Quit => (true, true),
            NextTab | PreviousTab => (true, focus.tabs > 1),
            NewPaneRight | NewPaneDown => (true, focus.can_split),
            SplitRight | SplitDown => (focus.pdf, focus.can_split),
            // Move needs another tab to leave behind (`canMoveActiveTabToNewWindow`).
            MoveTabToNewWindow => (true, open && focus.tabs > 1 && !focus.moving),
            MergeWindows => (true, focus.other_windows > 0 && !focus.moving),
        };
        State {
            target: focus.document,
            visible,
            selected,
            enabled: visible
                && available
                && !focus.modal
                && !focus.busy
                && (!focus.scan || self.beside_scan()),
        }
    }

    pub fn shortcut(event: &KeyDownEvent) -> Option<Self> {
        use Action::*;
        use Command::*;
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        let key = stroke.key.as_str();
        // Ctrl+Tab cycles tabs on every platform (`resolveCtrlTabShortcutAction`).
        if key == "tab" && m.control && !m.alt && !m.platform && !m.function {
            return Some(if m.shift { PreviousTab } else { NextTab });
        }
        // Back and Forward: Alt+Left and Alt+Right off macOS; AltGr (Ctrl+Alt) is not one.
        if !cfg!(target_os = "macos")
            && m.alt
            && !m.control
            && !m.platform
            && !m.shift
            && !m.function
            && !event.is_held
        {
            match key {
                "left" => return Some(Reader(NavigateBack)),
                "right" => return Some(Reader(NavigateForward)),
                _ => {}
            }
        }
        if event.prefer_character_input || m.alt || m.function {
            return None;
        }
        let primary = if cfg!(target_os = "macos") {
            m.platform && !m.control
        } else {
            m.control && !m.platform
        };
        let action = match (primary, m.shift, key) {
            (true, false, "[") if cfg!(target_os = "macos") => Reader(NavigateBack),
            (true, false, "]") if cfg!(target_os = "macos") => Reader(NavigateForward),
            (true, false, "b") => Reader(ToggleSidebar),
            (true, false, "t") => NewTab,
            (true, false, "\\") => NewPaneRight,
            (true, false, "q") => Quit,
            (false, false, "f11") if !m.modified() => Reader(Fullscreen),
            (false, false, "f10") if !m.modified() => Menu,
            (true, false, "o") => Reader(OpenFile),
            (true, false, "p") => Reader(Print),
            (true, false, "g") => Reader(PageNavigation),
            (true, false, ",") => Reader(Settings),
            (true, false, "s") => Reader(Save),
            (true, true, "s") => Reader(SaveAs),
            (true, true, "h") => Highlight,
            (true, true, "n") => Reader(QuickNote),
            (true, true, "e") => Reader(ExportDocx),
            (true, false, "c") => Copy,
            // insertImageFromFile and pasteImageFromClipboard (`shortcuts.ts`); Ctrl+V pastes an image too.
            (true, true, "i") => Image,
            (true, true | false, "v") => PasteImage,
            (true, false, "a") => SelectAll,
            (true, false, "f") => Find,
            (true, false, "w") => Close,
            (true, false, "z") => Reader(Undo),
            // Ctrl+Y as well, never Cmd+Y (`useTabsShellBindings.ts`).
            (true, true, "z") => Reader(Redo),
            (true, false, "y") if m.control => Reader(Redo),
            (true, _, "=" | "+") => Reader(Zoom),
            (true, false, "-") => ZoomOut,
            (true, false, "0") => Reader(ActualSize),
            (true, false, "1") => Reader(FitWidth),
            (true, false, "2") => Reader(FitHeight),
            _ => return None,
        };
        if event.is_held && !matches!(action, Reader(Zoom) | ZoomOut) {
            return None;
        }
        Some(action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                        composing: true,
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
            assert_eq!(
                state.enabled,
                matches!(command, Settings | Fullscreen | OpenFile)
            );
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
                composing: true,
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
            composing: true,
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
    fn no_repeat_open_or_altgr_accelerator() {
        let key = if cfg!(target_os = "macos") {
            "cmd-o"
        } else {
            "ctrl-o"
        };
        let mut event = KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert_eq!(
            Action::shortcut(&event),
            Some(Action::Reader(Command::OpenFile))
        );
        event.keystroke.key = "g".into();
        assert_eq!(
            Action::shortcut(&event),
            Some(Action::Reader(Command::PageNavigation))
        );
        event.keystroke.modifiers.shift = true;
        event.keystroke.key = "i".into();
        assert_eq!(Action::shortcut(&event), Some(Action::Image));
        event.keystroke.key = "v".into();
        assert_eq!(Action::shortcut(&event), Some(Action::PasteImage));
        event.keystroke.modifiers.shift = false;
        assert_eq!(Action::shortcut(&event), Some(Action::PasteImage));
        event.keystroke.key = "o".into();
        event.is_held = true;
        assert_eq!(Action::shortcut(&event), None);
        event.is_held = false;
        event.keystroke.modifiers.alt = true;
        event.prefer_character_input = true;
        assert_eq!(Action::shortcut(&event), None);
    }
}
