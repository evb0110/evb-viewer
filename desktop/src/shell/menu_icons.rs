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
        other => other.descriptor().2,
    }
}

/// The icon of a nested submenu named `name` in the reader's language, as Stable's File menu
/// shows it.
pub fn submenu(name: &str, strings: &Strings) -> Option<&'static str> {
    [
        ("menu.openRecent", "ph:clock"),
        ("menu.exportRaster", "ph:images"),
        ("menu.pdfMaintenance", "ph:gauge"),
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
}
