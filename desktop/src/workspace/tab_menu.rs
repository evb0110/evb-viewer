//! A tab's context menu (`TabBar.vue`, W17): its commands in Stable's sections and order, for the
//! tab it was opened on. Opening it changes nothing. The chosen command acts on that tab.
use super::window::WorkspaceHandle;
use crate::shell::catalog::Strings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabCommand {
    NewTab,
    ReopenClosedTab,
    Close,
    CloseOthers,
    CloseToRight,
    SplitRight,
    SplitDown,
    RevealInFolder,
    CopyPath,
    MoveToNewWindow,
    MoveToWindow(WorkspaceHandle),
}

impl TabCommand {
    /// Stable's icon for the command (`TabBar.vue`).
    pub fn icon(self) -> &'static str {
        match self {
            Self::NewTab => "ph:plus",
            Self::ReopenClosedTab => "ph:arrow-counter-clockwise",
            Self::Close => "ph:x",
            Self::CloseOthers => "ph:x-circle",
            Self::CloseToRight => "ph:arrow-line-right",
            Self::SplitRight => "ph:square-split-horizontal",
            Self::SplitDown => "ph:square-split-vertical",
            Self::RevealInFolder => "ph:folder-open",
            Self::CopyPath => "ph:copy",
            Self::MoveToNewWindow | Self::MoveToWindow(_) => "ph:arrow-square-out",
        }
    }

    /// Stable's menu section (`menuSections`): tabs, splits, the file, windows.
    pub fn section(self) -> u8 {
        match self {
            Self::NewTab
            | Self::ReopenClosedTab
            | Self::Close
            | Self::CloseOthers
            | Self::CloseToRight => 0,
            Self::SplitRight | Self::SplitDown => 1,
            Self::RevealInFolder | Self::CopyPath => 2,
            Self::MoveToNewWindow | Self::MoveToWindow(_) => 3,
        }
    }
}

/// What the commands depend on, read when the menu opens.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The tab's place in its pane, and the pane's tab count.
    pub index: usize,
    pub pane_tabs: usize,
    /// Tabs in the window.
    pub window_tabs: usize,
    /// A tab of this window is moving to or from another window.
    pub moving: bool,
    pub can_split: bool,
    /// The tab's document has a file on disk.
    pub has_file: bool,
    /// The other windows, by title.
    pub others: Vec<(WorkspaceHandle, String)>,
}

/// The menu's commands with their labels and disabled states (`TabBar.vue` `menuSections`).
pub fn commands(context: &Context, strings: &Strings) -> Vec<(TabCommand, String, bool)> {
    use TabCommand::*;
    let mut commands = vec![
        (NewTab, false),
        (ReopenClosedTab, false),
        (Close, context.moving),
        (CloseOthers, context.moving || context.pane_tabs <= 1),
        (
            CloseToRight,
            context.moving || context.index + 1 >= context.pane_tabs,
        ),
        (SplitRight, context.moving || !context.can_split),
        (SplitDown, context.moving || !context.can_split),
    ];
    if context.has_file {
        commands.extend([(RevealInFolder, false), (CopyPath, false)]);
    }
    commands.push((MoveToNewWindow, context.moving || context.window_tabs <= 1));
    let mut labelled: Vec<_> = commands
        .into_iter()
        .map(|(command, disabled)| {
            let key = match command {
                NewTab => "tabs.newTab",
                ReopenClosedTab => "tabs.reopenClosedTab",
                Close => "tabs.closeTab",
                CloseOthers => "tabs.closeOthers",
                CloseToRight => "tabs.closeToRight",
                SplitRight => "menu.splitEditorRight",
                SplitDown => "menu.splitEditorDown",
                RevealInFolder => "status.showInFolder",
                CopyPath => "tabs.copyPath",
                MoveToNewWindow => "menu.moveTabToNewWindow",
                MoveToWindow(_) => unreachable!("labelled below"),
            };
            (command, strings.text(key).to_owned(), disabled)
        })
        .collect();
    let move_to = strings.text("menu.moveTabToWindow");
    labelled.extend(context.others.iter().map(|(handle, title)| {
        (
            MoveToWindow(*handle),
            format!("{move_to}: \u{2068}{title}\u{2069}"),
            context.moving,
        )
    }));
    labelled
}

#[cfg(test)]
mod tests {
    use super::{TabCommand::*, *};

    fn items(context: &Context) -> Vec<(TabCommand, bool)> {
        commands(context, &Strings::default())
            .into_iter()
            .map(|(command, _, disabled)| (command, disabled))
            .collect()
    }

    #[test]
    fn the_menu_offers_stables_commands_where_they_apply() {
        // The only tab of a window, with no file: unavailable tab/window actions stay grey.
        let alone = Context {
            pane_tabs: 1,
            window_tabs: 1,
            can_split: true,
            ..Context::default()
        };
        assert_eq!(
            items(&alone),
            [
                (NewTab, false),
                (ReopenClosedTab, false),
                (Close, false),
                (CloseOthers, true),
                (CloseToRight, true),
                (SplitRight, false),
                (SplitDown, false),
                (MoveToNewWindow, true),
            ]
        );
        // The middle of three tabs of a saved PDF.
        let middle = Context {
            index: 1,
            pane_tabs: 3,
            window_tabs: 3,
            can_split: true,
            has_file: true,
            ..Context::default()
        };
        assert_eq!(
            items(&middle),
            [
                (NewTab, false),
                (ReopenClosedTab, false),
                (Close, false),
                (CloseOthers, false),
                (CloseToRight, false),
                (SplitRight, false),
                (SplitDown, false),
                (RevealInFolder, false),
                (CopyPath, false),
                (MoveToNewWindow, false),
            ]
        );
        // The last tab cannot close tabs to its right; a full layout cannot split.
        let last = Context {
            index: 2,
            can_split: false,
            ..middle.clone()
        };
        assert_eq!(
            items(&last),
            [
                (NewTab, false),
                (ReopenClosedTab, false),
                (Close, false),
                (CloseOthers, false),
                (CloseToRight, true),
                (SplitRight, true),
                (SplitDown, true),
                (RevealInFolder, false),
                (CopyPath, false),
                (MoveToNewWindow, false),
            ]
        );
        // While a tab moves between windows, tab-closing, splitting and moving stay grey.
        let moving = Context {
            moving: true,
            ..middle
        };
        assert_eq!(
            items(&moving),
            [
                (NewTab, false),
                (ReopenClosedTab, false),
                (Close, true),
                (CloseOthers, true),
                (CloseToRight, true),
                (SplitRight, true),
                (SplitDown, true),
                (RevealInFolder, false),
                (CopyPath, false),
                (MoveToNewWindow, true),
            ]
        );
    }
}
