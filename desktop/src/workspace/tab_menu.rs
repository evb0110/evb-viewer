//! A tab's context menu (`TabBar.vue`, W17): its commands in Stable's sections and order, for the
//! tab it was opened on. Opening it changes nothing; the chosen command brings that tab to the
//! front and acts on it (`handleTabContextCommand`). The list is separate from the surface that
//! shows it, so an anchored menu can replace the command list without changing either.
use super::{actions::MoveTabToWindow, window::WorkspaceHandle};
use crate::shell::{catalog::Strings, commands};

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

    /// The unified GPUI action dispatched for this tab context-menu command (C4).
    pub fn gpui_action(self) -> Box<dyn gpui::Action> {
        match self {
            Self::NewTab => Box::new(commands::NewTab),
            Self::ReopenClosedTab => Box::new(commands::ReopenClosedTab),
            Self::Close => Box::new(commands::Close),
            Self::CloseOthers => Box::new(commands::CloseOtherTabs),
            Self::CloseToRight => Box::new(commands::CloseTabsToRight),
            Self::SplitRight => Box::new(commands::SplitRight),
            Self::SplitDown => Box::new(commands::SplitDown),
            Self::RevealInFolder => Box::new(commands::RevealInFolder),
            Self::CopyPath => Box::new(commands::CopyPath),
            Self::MoveToNewWindow => Box::new(commands::MoveTabToNewWindow),
            Self::MoveToWindow(handle) => Box::new(MoveTabToWindow {
                window: handle.window_id().as_u64(),
            }),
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
    /// At least one closed document tab is available to reopen.
    pub can_reopen_closed_tab: bool,
    /// The other windows, by title.
    pub others: Vec<(WorkspaceHandle, String)>,
}

/// The menu's commands with their labels (`TabBar.vue` `menuSections`).
pub fn commands(context: &Context, strings: &Strings) -> Vec<(TabCommand, String)> {
    use TabCommand::*;
    let can_close = !context.moving;
    let mut commands = vec![NewTab];
    if context.can_reopen_closed_tab {
        commands.push(ReopenClosedTab);
    }
    if can_close {
        commands.push(Close);
    }
    if can_close && context.pane_tabs > 1 {
        commands.push(CloseOthers);
    }
    if can_close && context.index + 1 < context.pane_tabs {
        commands.push(CloseToRight);
    }
    if !context.moving && context.can_split {
        commands.extend([SplitRight, SplitDown]);
    }
    if context.has_file {
        commands.extend([RevealInFolder, CopyPath]);
    }
    if !context.moving && context.window_tabs > 1 {
        commands.push(MoveToNewWindow);
    }
    let mut labelled: Vec<_> = commands
        .into_iter()
        .map(|command| {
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
            (command, strings.text(key).to_owned())
        })
        .collect();
    if !context.moving {
        let move_to = strings.text("menu.moveTabToWindow");
        labelled.extend(context.others.iter().map(|(handle, title)| {
            (
                MoveToWindow(*handle),
                format!("{move_to}: \u{2068}{title}\u{2069}"),
            )
        }));
    }
    labelled
}

#[cfg(test)]
mod tests {
    use super::{TabCommand::*, *};

    fn kinds(context: &Context) -> Vec<TabCommand> {
        commands(context, &Strings::default())
            .into_iter()
            .map(|(command, _)| command)
            .collect()
    }

    #[test]
    fn the_menu_offers_stables_commands_where_they_apply() {
        // The only tab of a window, with no file: a new tab, closing it and splitting.
        let alone = Context {
            pane_tabs: 1,
            window_tabs: 1,
            can_split: true,
            ..Context::default()
        };
        assert_eq!(kinds(&alone), [NewTab, Close, SplitRight, SplitDown]);
        let with_closed = Context {
            can_reopen_closed_tab: true,
            ..alone.clone()
        };
        assert_eq!(
            kinds(&with_closed),
            [NewTab, ReopenClosedTab, Close, SplitRight, SplitDown]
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
            kinds(&middle),
            [
                NewTab,
                Close,
                CloseOthers,
                CloseToRight,
                SplitRight,
                SplitDown,
                RevealInFolder,
                CopyPath,
                MoveToNewWindow
            ]
        );
        // The last tab cannot close tabs to its right; a full layout cannot split.
        let last = Context {
            index: 2,
            can_split: false,
            ..middle.clone()
        };
        assert_eq!(
            kinds(&last),
            [
                NewTab,
                Close,
                CloseOthers,
                RevealInFolder,
                CopyPath,
                MoveToNewWindow
            ]
        );
        // While a tab moves between windows, only New Tab and the file's commands stay.
        let moving = Context {
            moving: true,
            ..middle
        };
        assert_eq!(kinds(&moving), [NewTab, RevealInFolder, CopyPath]);
    }

    #[test]
    fn every_tab_command_maps_to_a_unified_gpui_action() {
        for command in [
            NewTab,
            Close,
            CloseOthers,
            CloseToRight,
            SplitRight,
            SplitDown,
            RevealInFolder,
            CopyPath,
            MoveToNewWindow,
        ] {
            assert!(!command.gpui_action().name().is_empty());
        }
    }
}
