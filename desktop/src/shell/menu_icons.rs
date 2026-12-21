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
