//! Platform menu actions of the workspace and their menus (`electron/menu.ts`).
//! A tab view receives them first; window actions reach the window root, application actions the app.
use super::session;
use crate::{application::update, shell::menus::MenuContext};
use gpui::{Action, App, MenuItem, actions};

pub use crate::shell::commands::{
    ClearRecent, MergeWindows, MoveTabToNewWindow, NewPaneDown, NewPaneRight, NewTab, NextTab,
    PreviousTab, Quit, ReopenClosedTab, SplitDown, SplitRight,
};

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRecent {
    pub path: std::path::PathBuf,
}

actions!(workspace, [RemoveUnavailableRecent]);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct MoveTabToWindow {
    pub window: u64,
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct MergeWindowInto {
    pub window: u64,
}

pub fn install(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| session::quit(cx));
    cx.on_action(|action: &OpenRecent, cx| session::open_recent(action.path.clone(), cx));
    cx.on_action(|_: &RemoveUnavailableRecent, cx| {
        if !update::sealed(cx) {
            session::remove_gone_recent(cx);
        }
    });
}

/// Builds the full menu context from the active workspace window, recent files
/// and open sibling windows.
pub fn context(cx: &App, label: impl Fn(&'static str) -> String) -> MenuContext {
    let recent = session::recent_entries(cx);
    let mut open_recent: Vec<MenuItem> = recent
        .iter()
        .map(|entry| {
            MenuItem::action(
                format!("{}  ·  {}", entry.file_name, entry.location(recent)),
                OpenRecent {
                    path: entry.original_path.clone().into(),
                },
            )
        })
        .collect();
    if open_recent.is_empty() {
        open_recent.push(MenuItem::action(label("menu.noRecentFiles"), ClearRecent).disabled(true));
    } else {
        open_recent.push(MenuItem::separator());
        if session::has_gone_recent(cx) {
            open_recent.push(MenuItem::action(
                label("menu.removeUnavailableRecentFiles"),
                RemoveUnavailableRecent,
            ));
        }
        open_recent.push(MenuItem::action(
            label("menu.clearRecentFiles"),
            ClearRecent,
        ));
    }
    let front_handle = session::front(cx);
    let front_id = front_handle.map(|handle| handle.window_id());
    let others: Vec<(u64, String)> = session::workspaces(cx)
        .into_iter()
        .filter(|handle| Some(handle.window_id()) != front_id)
        .enumerate()
        .map(|(index, handle)| {
            // A window is named by its title (W20); one being updated now is
            // named by its place.
            let name = handle.read(cx).map_or_else(
                |_| format!("{} {}", crate::version::product_name(), index + 1),
                |workspace| workspace.title().to_owned(),
            );
            (handle.window_id().as_u64(), name)
        })
        .collect();
    let targets = |merge: bool| -> Vec<MenuItem> {
        if others.is_empty() {
            return vec![
                MenuItem::action(label("menu.noOtherWindows"), ClearRecent).disabled(true),
            ];
        }
        others
            .iter()
            .map(|(window, name)| {
                if merge {
                    MenuItem::action(name.clone(), MergeWindowInto { window: *window })
                } else {
                    MenuItem::action(name.clone(), MoveTabToWindow { window: *window })
                }
            })
            .collect()
    };
    let mut snapshot = front_handle
        .and_then(|handle| handle.read(cx).ok())
        .map(|workspace| workspace.menu_snapshot())
        .unwrap_or_default();
    snapshot.focus.can_reopen_closed_tab = session::has_closed_tabs(cx);
    MenuContext {
        is_mac: cfg!(target_os = "macos"),
        has_window: front_handle.is_some(),
        focus: snapshot.focus,
        text_edit: snapshot.text_edit,
        scan_undo: snapshot.scan_undo,
        scan_redo: snapshot.scan_redo,
        updates_supported: update::supported(cx),
        recent: open_recent,
        move_targets: targets(false),
        merge_targets: targets(true),
        has_other_windows: !others.is_empty(),
    }
}
