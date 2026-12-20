//! One snapshot drives menus, key dispatch, accessible actions and buttons.
//! The interpreter recomputes it before execution; labels never identify a target.
use super::catalog::Command;
use gpui::KeyDownEvent;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Reader(Command),
    ZoomOut,
    RotateLeft,
    RotateRight,
    Highlight,
    Close,
    Menu,
    Copy,
    Edit,
    /// Arms one drag that zooms to the dragged area (#2510).
    ZoomToArea,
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
    pub zoom_area: bool,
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
            Self::Close => ("close", "common.close", "ph:x"),
            Self::Menu => ("menu", "toolbar.appMenu", "ph:list"),
            Self::Copy => ("copy", "menu.copy", "ph:copy"),
            Self::Edit => ("edit", "toolbar.annotations", "ph:pencil-simple"),
            Self::ZoomToArea => ("zoom-to-area", "zoom.zoomToArea", "ph:selection-plus"),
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
            Reader(OpenFile) => "O",
            Reader(PageNavigation) => "G",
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
            Action::Highlight => "Shift+H",
            Action::Menu => return "F10".into(),
            _ => return String::new(),
        };
        format!("{prefix}{key}")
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
            Reader(ViewMode) => focus.facing,
            ZoomToArea => focus.zoom_area,
            _ => false,
        };
        let (visible, available) = match self {
            Reader(OpenFile | Settings | Fullscreen) | Menu => (true, true),
            Close => (true, true),
            Reader(
                Zoom | ActualSize | ContinuousScroll | FitWidth | FitHeight | PageNavigation
                | DragMode | ViewMode,
            )
            | ZoomToArea
            | ZoomOut
            | RotateLeft
            | RotateRight => (open, !focus.composing),
            Reader(QuickNote) | Edit => (focus.pdf, editing),
            Highlight => (focus.pdf, editing && focus.has_selection),
            Copy => (open, !focus.composing && focus.has_selection),
            Reader(Undo) => (focus.pdf, editing && focus.undo),
            Reader(Redo) => (focus.pdf, editing && focus.redo),
            Reader(Save | SaveAs) => (focus.pdf, editing && focus.dirty),
            // Later stages own the remaining reader effects. No placeholder
            // dispatch may claim success for a command that has no effect yet.
            Reader(_) => (false, false),
        };
        State {
            target: focus.document,
            visible,
            selected,
            enabled: visible && available && !focus.modal && !focus.busy,
        }
    }

    pub fn shortcut(event: &KeyDownEvent) -> Option<Self> {
        use Action::*;
        use Command::*;
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        if event.prefer_character_input || m.alt || m.function {
            return None;
        }
        let primary = if cfg!(target_os = "macos") {
            m.platform && !m.control
        } else {
            m.control && !m.platform
        };
        let key = stroke.key.as_str();
        let action = match (primary, m.shift, key) {
            (false, false, "f11") if !m.modified() => Reader(Fullscreen),
            (false, false, "f10") if !m.modified() => Menu,
            (true, false, "o") => Reader(OpenFile),
            (true, false, "g") => Reader(PageNavigation),
            (true, false, ",") => Reader(Settings),
            (true, false, "s") => Reader(Save),
            (true, true, "s") => Reader(SaveAs),
            (true, true, "h") => Highlight,
            (true, true, "n") => Reader(QuickNote),
            (true, false, "c") => Copy,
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
        event.keystroke.key = "o".into();
        event.is_held = true;
        assert_eq!(Action::shortcut(&event), None);
        event.is_held = false;
        event.keystroke.modifiers.alt = true;
        event.prefer_character_input = true;
        assert_eq!(Action::shortcut(&event), None);
    }
}
