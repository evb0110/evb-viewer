pub mod catalog;
pub mod commands;
pub mod icons;
mod menus;
pub mod settings;
pub mod status;
pub mod theme;

use crate::{application::update, field, workspace::session};
use gpui::{App, Menu, MenuItem, OsAction, Window};
use settings::Settings;

pub use commands::{
    BringAllToFront, CheckForUpdates, Close, Fullscreen, Hide, HideOthers, Open, Preferences,
    ShowAll,
};

pub fn install(cx: &mut App) {
    commands::bind_keys(cx);
    if update::supported(cx) {
        cx.on_action(|_: &CheckForUpdates, cx| update::perform(update::Command::Check, cx));
    }
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &BringAllToFront, cx| cx.activate(true));
    // Windowless app-level actions (W21 on macOS when all windows are closed):
    // open workspace windows consume these first; these global fallbacks run
    // only when no workspace window is active.
    cx.on_action(|_: &Open, cx| {
        session::run_in_window(commands::Action::Reader(catalog::Command::OpenFile), cx)
    });
    cx.on_action(|_: &commands::NewTab, cx| {
        session::reopen(cx);
    });
    cx.on_action(|_: &Preferences, cx| {
        session::run_in_window(commands::Action::Reader(catalog::Command::Settings), cx)
    });
    cx.on_action(|_: &commands::CombineFiles, cx| {
        session::run_in_window(commands::Action::CombineFiles, cx)
    });
    cx.on_action(|_: &commands::ClearRecent, cx| {
        session::run_in_window(commands::Action::ClearRecent, cx)
    });
    // W26: drain any settings edits (including those made during the final flush) before quit.
    cx.on_app_quit(|cx| {
        let drained = Settings::drain(cx);
        async move {
            let _ = drained.await;
        }
    })
    .detach();
    menus(cx);
    // A native text field handles Escape as an action before key-down
    // bubbles. In Zen mode the first Escape belongs to the window instead.
    cx.intercept_keystrokes(|event, window, cx| {
        let key = &event.keystroke;
        if key.key == "escape"
            && !key.modifiers.modified()
            && fullscreen(window)
            && window.is_window_active()
        {
            cx.stop_propagation();
            toggle_fullscreen(window);
        }
    })
    .detach();
}

pub fn menus(cx: &mut App) {
    let strings = cx.global::<Settings>().active.strings.clone();
    let label = |key| strings.text(key).to_owned();
    let mut app_items = vec![MenuItem::action(label("toolbar.settings"), Preferences)];
    if update::supported(cx) {
        app_items.push(MenuItem::action(
            label("menu.checkForUpdates"),
            CheckForUpdates,
        ));
    }
    // M14: tabs, panes, recent files and windows.
    let workspace = cx
        .has_global::<crate::workspace::session::Session>()
        .then(|| crate::workspace::actions::items(cx, label));
    let (file, view, window) = match workspace {
        Some(items) => (items.file, items.view, Some(items.window)),
        None => (Vec::new(), Vec::new(), None),
    };
    let mut menus = vec![
        Menu::new(crate::version::product_name()).items(app_items),
        Menu::new(label("menu.file")).items(
            [MenuItem::action(label("menu.openFile"), Open)]
                .into_iter()
                .chain(file)
                .chain([MenuItem::action(label("menu.closeTab"), Close)]),
        ),
        Menu::new(label("menu.edit")).items([
            MenuItem::os_action(label("menu.cut"), field::Cut, OsAction::Cut),
            MenuItem::os_action(label("menu.copy"), field::Copy, OsAction::Copy),
            MenuItem::os_action(label("menu.paste"), field::Paste, OsAction::Paste),
            MenuItem::os_action(
                label("menu.selectAll"),
                field::SelectAll,
                OsAction::SelectAll,
            ),
        ]),
        Menu::new(label("menu.view")).items(
            [MenuItem::action(label("toolbar.fullscreen"), Fullscreen)]
                .into_iter()
                .chain(view),
        ),
    ];
    menus.extend(window);
    if !cx
        .get_menus()
        .is_some_and(|current| menus::matches(&current, &menus))
    {
        cx.set_menus(menus);
    }
}

pub fn fullscreen(window: &Window) -> bool {
    window.is_simple_fullscreen() || window.is_fullscreen()
}

pub fn toggle_fullscreen(window: &Window) {
    // GPUI preserves the previous platform frame, including maximized state.
    // Reader fullscreen on macOS stays in this Space. An existing system
    // fullscreen leaves through the same system transition that entered it.
    if cfg!(target_os = "macos") && (window.is_simple_fullscreen() || !window.is_fullscreen()) {
        window.toggle_simple_fullscreen();
    } else {
        window.toggle_fullscreen();
    }
}
