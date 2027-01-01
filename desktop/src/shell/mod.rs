pub mod catalog;
pub mod commands;
pub mod icons;
pub mod menu_icons;
pub(crate) mod menus;
pub(crate) mod picker;
pub mod placement;
pub mod reveal;
pub mod settings;
pub mod status;
#[allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "an owner in clippy.toml"
)]
pub mod theme;
pub(crate) mod unprotected_notice;

use crate::{application::update, workspace::session};
use gpui::{App, Window};
use settings::Settings;

pub use commands::{
    About, Acknowledgements, BringAllToFront, CheckForUpdates, Hide, HideOthers, Open, Preferences,
    ShowAll,
};

/// The public issue form. Nothing about the document or computer is sent along.
const REPORT_URL: &str = "https://github.com/evb0110/evb-viewer/issues/new?template=bug_report.yml";

/// The website's documentation in the reader's language.
fn guide_url(language: &str) -> String {
    match language {
        "en" => "https://evb-viewer.com/docs".to_owned(),
        code => format!("https://evb-viewer.com/{code}/docs"),
    }
}

pub fn install(cx: &mut App) {
    commands::bind_keys(cx);
    if update::supported(cx) {
        cx.on_action(|_: &CheckForUpdates, cx| {
            session::show_updates_without_status_bar(cx);
            update::perform(update::Command::Check, cx);
        });
    }
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &BringAllToFront, cx| {
        #[cfg(target_os = "macos")]
        gpui_platform_macos::arrange_windows_in_front();
        cx.activate(true);
    });
    cx.on_action(|_: &About, cx| {
        #[cfg(target_os = "macos")]
        {
            let _ = cx;
            gpui_platform_macos::show_about_panel();
        }
        #[cfg(not(target_os = "macos"))]
        session::show_about_window(cx);
    });
    cx.on_action(|_: &Acknowledgements, cx| {
        session::show_acknowledgements(cx);
    });
    cx.on_action(|_: &commands::Guide, cx| {
        let language = catalog::LANGUAGES[cx.global::<Settings>().active.strings.language].0;
        cx.open_url(&guide_url(language));
    });
    cx.on_action(|_: &commands::KeyboardShortcuts, cx| session::show_shortcuts(cx));
    cx.on_action(|_: &commands::ReportProblem, cx| cx.open_url(REPORT_URL));
    cx.on_action(|_: &commands::ShowLog, cx| {
        crate::app_log::reveal(cx);
    });
    cx.on_action(|_: &commands::SaveLog, cx| session::save_log(cx));
    // Windowless app-level actions (W21 on macOS when all windows are closed):
    // open workspace windows consume these first; these global fallbacks run
    // only when no workspace window is active.
    cx.on_action(|_: &Open, cx| {
        session::run_in_window(commands::Action::Reader(catalog::Command::OpenFile), cx)
    });
    cx.on_action(|_: &commands::NewTab, cx| {
        session::reopen(cx);
    });
    cx.on_action(|_: &commands::NewWhiteboard, cx| {
        session::run_in_window(commands::Action::NewWhiteboard, cx)
    });
    cx.on_action(|_: &commands::ReopenClosedTab, cx| {
        session::run_in_window(commands::Action::ReopenClosedTab, cx)
    });
    cx.on_action(|_: &Preferences, cx| {
        session::run_in_window(commands::Action::Reader(catalog::Command::Settings), cx)
    });
    // Fullscreen hides the controls that may hold focus; the menu must still leave it.
    cx.on_action(|_: &commands::Fullscreen, cx| {
        session::run_in_window(commands::Action::Reader(catalog::Command::Fullscreen), cx)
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
            crate::app_log::flush();
        }
    })
    .detach();
    menus(cx);
    // A native text field handles Escape as an action before key-down
    // bubbles. In Zen mode Escape closes an open popup menu or dialog first,
    // and otherwise leaves fullscreen.
    cx.intercept_keystrokes(|event, window, cx| {
        let key = &event.keystroke;
        // GPUI reports a modifier tapped alone as a key of that name.
        if !["shift", "control", "alt", "platform", "function"].contains(&&*key.key) {
            evb_pointer::SCROLL_ENDED.set(true);
        }
        if key.key == "escape"
            && !key.modifiers.modified()
            && fullscreen(window)
            && window.is_window_active()
            && crate::workspace::window::escape_fullscreen(window, cx)
        {
            cx.stop_propagation();
        }
    })
    .detach();
}

pub fn menus(cx: &mut App) {
    let strings = cx.global::<Settings>().active.strings.clone();
    let label = |key| strings.text(key).to_owned();
    let ctx = if cx.has_global::<crate::workspace::session::Session>() {
        crate::workspace::actions::context(cx, label)
    } else {
        menus::MenuContext {
            is_mac: cfg!(target_os = "macos"),
            has_window: false,
            focus: commands::Focus::default(),
            text_edit: None,
            scan_undo: false,
            scan_redo: false,
            updates_supported: update::supported(cx),
            recent: Vec::new(),
            move_targets: Vec::new(),
            merge_targets: Vec::new(),
            has_other_windows: false,
        }
    };
    let menus = menus::build(ctx, &strings);
    if !cx
        .get_menus()
        .is_some_and(|current| menus::matches(&current, &menus))
    {
        cx.set_menus(menus);
        #[cfg(target_os = "macos")]
        gpui_platform_macos::set_system_menus(
            strings.text("menu.window"),
            strings.text("menu.help"),
        );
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
