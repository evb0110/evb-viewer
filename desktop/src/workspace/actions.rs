//! Platform menu actions of the workspace and their menus (`electron/menu.ts`: File, View and Window).
//! A tab view receives them first; window actions reach the window root, application actions the app.
use super::session;
use gpui::{Action, App, Menu, MenuItem, actions};

actions!(
    workspace,
    [
        NewTab,
        NextTab,
        PreviousTab,
        NewPaneRight,
        NewPaneDown,
        SplitRight,
        SplitDown,
        MoveTabToNewWindow,
        NavigateBack,
        NavigateForward,
        ToggleSidebar,
        Quit,
        ClearRecent
    ]
);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRecent {
    pub index: usize,
}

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
    cx.on_action(|_: &ClearRecent, cx| session::clear_recent(cx));
    cx.on_action(|action: &OpenRecent, cx| {
        if let Some((_, path)) = session::recent_files(cx).get(action.index).cloned() {
            crate::application::submit(vec![path], cx);
        }
    });
}

/// The workspace's items for the File, View and Window menus.
pub struct Items {
    pub file: Vec<MenuItem>,
    pub view: Vec<MenuItem>,
    pub window: Menu,
}

pub fn items(cx: &App, label: impl Fn(&'static str) -> String) -> Items {
    let recent = session::recent_files(cx);
    let mut open_recent: Vec<MenuItem> = recent
        .iter()
        .enumerate()
        .map(|(index, (name, _))| MenuItem::action(name.clone(), OpenRecent { index }))
        .collect();
    if open_recent.is_empty() {
        open_recent.push(MenuItem::action(label("menu.noRecentFiles"), ClearRecent).disabled(true));
    } else {
        open_recent.push(MenuItem::separator());
        open_recent.push(MenuItem::action(
            label("menu.clearRecentFiles"),
            ClearRecent,
        ));
    }
    let front = cx.active_window().map(|window| window.window_id());
    let others: Vec<(u64, String)> = session::workspaces(cx)
        .into_iter()
        .filter(|handle| Some(handle.window_id()) != front)
        .enumerate()
        .map(|(index, handle)| {
            (
                handle.window_id().as_u64(),
                format!("{} {}", crate::version::product_name(), index + 1),
            )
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
    Items {
        file: vec![
            MenuItem::action(label("menu.newTab"), NewTab),
            MenuItem::submenu(Menu::new(label("menu.openRecent")).items(open_recent)),
        ],
        view: vec![
            MenuItem::action(label("menu.navigateBack"), NavigateBack),
            MenuItem::action(label("menu.navigateForward"), NavigateForward),
            MenuItem::action(label("toolbar.toggleSidebar"), ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action(label("menu.splitEditorRight"), SplitRight),
            MenuItem::action(label("menu.splitEditorDown"), SplitDown),
            MenuItem::action(label("menu.newPaneRight"), NewPaneRight),
            MenuItem::action(label("menu.newPaneDown"), NewPaneDown),
        ],
        window: Menu::new(label("menu.window")).items([
            MenuItem::action(label("menu.moveActiveTabToNewWindow"), MoveTabToNewWindow),
            MenuItem::submenu(Menu::new(label("menu.moveActiveTabToWindow")).items(targets(false))),
            MenuItem::submenu(Menu::new(label("menu.mergeWindowInto")).items(targets(true))),
            MenuItem::separator(),
            MenuItem::action(label("menu.quit"), Quit),
        ]),
    }
}
