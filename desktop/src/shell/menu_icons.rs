//! The Phosphor icons Stable's menus show beside their commands (`AppDropdownMenu` items,
//! `TabBar.vue`, `PdfPageContextMenu.vue`).
use super::{catalog::Strings, commands::Action};

/// The icon of a command's menu row, or empty.
pub fn icon(action: Action) -> &'static str {
    use Action::*;
    match action {
        SplitRight | NewPaneRight => "ph:square-split-horizontal",
        SplitDown | NewPaneDown => "ph:square-split-vertical",
        MoveTabToNewWindow => "ph:arrow-square-out",
        ExportImages | ExportTiff => "ph:images",
        CombineFiles => "ph:stack",
        InsertPagesBefore | InsertPagesAfter => "ph:file-plus",
        ExtractPages => "ph:export",
        RotatePagesClockwise => "ph:arrow-clockwise",
        RotatePagesCounterclockwise => "ph:arrow-counter-clockwise",
        SetOpeningPage => "ph:book-open",
        ResetOpeningPage => "ph:arrow-u-up-left",
        DeletePages => "ph:trash",
        Edit => "ph:chat-circle-dots",
        // The shared table gives these the icons of Find and Equal Widths.
        Reader(super::catalog::Command::ActualSize) => "ph:number-square-one",
        EqualizePageSizes => "ph:files",
        other => other.descriptor().2,
    }
}

/// The icon of an OS text-edit action in the in-window Edit menu.
pub fn os_action(action: gpui::OsAction) -> &'static str {
    match action {
        gpui::OsAction::Cut => "ph:scissors",
        gpui::OsAction::Copy => "ph:copy",
        gpui::OsAction::Paste => "ph:clipboard-text",
        gpui::OsAction::SelectAll => "ph:selection-all",
        gpui::OsAction::Undo => "ph:arrow-u-up-left",
        gpui::OsAction::Redo => "ph:arrow-u-up-right",
    }
}

/// The icon of a GPUI menu action, including window actions without an [`Action`] variant.
pub fn gpui_action(action: &dyn gpui::Action) -> &'static str {
    if let Some(command) = Action::from_gpui_action(action) {
        return icon(command);
    }
    if action.as_any().is::<super::commands::Minimize>() {
        "ph:minus"
    } else if action.as_any().is::<super::commands::SaveLog>() {
        "ph:floppy-disk"
    } else if action.as_any().is::<super::commands::ShowLog>() {
        "ph:folder-open"
    } else if action.as_any().is::<super::commands::Guide>() {
        "ph:book-open"
    } else if action.as_any().is::<super::commands::KeyboardShortcuts>() {
        "ph:keyboard"
    } else if action.as_any().is::<super::commands::ReportProblem>() {
        "ph:warning-circle"
    } else if action.as_any().is::<crate::field::NextMatch>() {
        "ph:arrow-down"
    } else if action.as_any().is::<crate::field::PreviousMatch>() {
        "ph:arrow-up"
    } else {
        ""
    }
}

/// The icon of a nested submenu named `name` in the reader's language, as Stable's menus show it.
pub fn submenu(name: &str, strings: &Strings) -> Option<&'static str> {
    [
        ("menu.openRecent", "ph:clock"),
        ("menu.exportRaster", "ph:images"),
        ("menu.pdfMaintenance", "ph:gauge"),
        ("menu.moveActiveTabToWindow", "ph:arrow-square-out"),
        ("menu.mergeWindowInto", "ph:browsers"),
        ("menu.troubleshooting", "ph:wrench"),
    ]
    .into_iter()
    .find(|(key, _)| strings.text(key) == name)
    .map(|(_, icon)| icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{catalog::Command, icons};

    #[test]
    fn annotate_and_scan_menu_actions_all_have_registered_icons() {
        let actions = [
            Action::Draw,
            Action::TextBox,
            Action::Reader(Command::QuickNote),
            Action::Highlight,
            Action::Underline,
            Action::StrikeOut,
            Action::Squiggly,
            Action::Rectangle,
            Action::Circle,
            Action::Line,
            Action::Arrow,
            Action::Image,
            Action::PasteImage,
            Action::PenTabletMode,
            Action::DeleteAnnotation,
            Action::Reader(Command::ScanCleanup),
            Action::Reader(Command::Ocr),
            Action::Reader(Command::ToggleTextReview),
            Action::Reader(Command::OptimizePdfForInteraction),
            Action::Reader(Command::Crop),
            Action::CombineFiles,
            Action::ExportImages,
            Action::ExportTiff,
            Action::Reader(Command::ExportDocx),
        ];
        for action in actions {
            let name = icon(action);
            assert!(!name.is_empty(), "menu action {action:?} must have an icon");
            assert!(
                icons::svg(name).is_some(),
                "menu icon {name} for {action:?} must be registered"
            );
        }
        assert_eq!(icon(Action::PasteImage), "ph:clipboard-text");
        assert_eq!(icon(Action::PenTabletMode), "ph:pen-nib");
        assert_eq!(icon(Action::Draw), "ph:pen-nib");
        assert_eq!(icon(Action::Edit), "ph:chat-circle-dots");
        assert_eq!(
            icon(Action::Reader(Command::QuickNote)),
            "ph:chat-circle-dots"
        );
        assert_eq!(icon(Action::ToggleAssistant), "ph:sparkle");
        assert!(icons::svg("ph:sparkle").is_some());
        assert_ne!(
            icon(Action::ToggleAssistant),
            icon(Action::Reader(Command::QuickNote))
        );
    }

    #[test]
    fn commands_beside_each_other_have_different_icons() {
        for (one, other) in [
            (Action::Find, Action::Reader(Command::ActualSize)),
            (Action::Close, Action::Quit),
            (Action::CloseWindow, Action::Quit),
            (Action::EqualizePageWidths, Action::EqualizePageSizes),
        ] {
            assert_ne!(icon(one), icon(other), "{one:?} and {other:?}");
            for action in [one, other] {
                assert!(icons::svg(icon(action)).is_some(), "{action:?}");
            }
        }
    }

    #[test]
    fn shortcut_hints_use_platform_symbols_on_macos_and_plus_on_other_os() {
        assert_eq!(
            Action::Reader(Command::QuickNote).hint_for_platform(true),
            "⇧⌘N"
        );
        assert_eq!(
            Action::Reader(Command::QuickNote).hint_for_platform(false),
            "Ctrl+Shift+N"
        );
        assert_eq!(
            Action::Reader(Command::SaveAs).hint_for_platform(true),
            "⇧⌘S"
        );
        assert_eq!(Action::PasteImage.hint_for_platform(true), "⇧⌘V");
        assert_eq!(Action::PenTabletMode.hint_for_platform(true), "⇧⌘D");
        assert_eq!(Action::PreviousTab.hint_for_platform(true), "⌃⇧⇥");
        assert_eq!(
            Action::PreviousTab.hint_for_platform(false),
            "Ctrl+Shift+Tab"
        );
        assert_eq!(Action::Reader(Command::Redo).hint_for_platform(true), "⇧⌘Z");
        assert_eq!(
            Action::Reader(Command::Redo).hint_for_platform(false),
            "Ctrl+Y"
        );
        for action in [
            Action::Reader(Command::QuickNote),
            Action::Reader(Command::SaveAs),
            Action::Reader(Command::ExportDocx),
            Action::Reader(Command::Redo),
            Action::ToggleAssistant,
            Action::MaximizePane,
            Action::PenTabletMode,
            Action::NewWhiteboard,
            Action::Highlight,
            Action::Image,
            Action::PasteImage,
            Action::PreviousTab,
        ] {
            let mac = action.hint_for_platform(true);
            assert!(
                !mac.contains("Shift+") && !mac.contains("Ctrl+"),
                "macOS shortcut for {action:?} must use symbols without Shift+/Ctrl+: {mac}"
            );
        }
    }

    #[test]
    fn edit_and_window_menu_items_have_registered_icons() {
        let strings = Strings::default();
        for action in [
            gpui::OsAction::Cut,
            gpui::OsAction::Copy,
            gpui::OsAction::Paste,
            gpui::OsAction::SelectAll,
            gpui::OsAction::Undo,
            gpui::OsAction::Redo,
        ] {
            let name = os_action(action);
            assert!(!name.is_empty(), "os action must have an icon");
            assert!(
                icons::svg(name).is_some(),
                "os action icon {name} must be registered"
            );
        }
        let minimize = gpui_action(&super::super::commands::Minimize);
        assert_eq!(minimize, "ph:minus");
        assert!(icons::svg(minimize).is_some());
        for action in [
            &super::super::commands::Guide as &dyn gpui::Action,
            &super::super::commands::KeyboardShortcuts,
            &super::super::commands::ReportProblem,
        ] {
            let name = gpui_action(action);
            assert!(icons::svg(name).is_some(), "{} icon", action.name());
        }

        for key in [
            "menu.moveActiveTabToWindow",
            "menu.mergeWindowInto",
            "menu.troubleshooting",
        ] {
            let name = submenu(strings.text(key), &strings)
                .unwrap_or_else(|| panic!("submenu {key} must have an icon"));
            assert!(
                icons::svg(name).is_some(),
                "submenu icon {name} for {key} must be registered"
            );
        }
    }
}
