//! Small standalone About window for Windows and Linux (matching macOS's
//! standard About panel). Compiled on all platforms so its layout, lifecycle,
//! and accessibility stay verified everywhere.

use crate::{
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, ControlStates as _, Heading as _, tokens,
    },
    version,
    workspace::session,
};
use gpui::{
    App, ClickEvent, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent, Role, Subscription,
    Window, div, img, prelude::*, px, relative,
};
use std::sync::{Arc, OnceLock};

#[cfg(any(test, not(target_os = "macos")))]
const ABOUT_WIDTH: f32 = 340.0;
#[cfg(any(test, not(target_os = "macos")))]
const ABOUT_HEIGHT: f32 = 320.0;
const ICON_SIZE: f32 = 64.0;

fn app_icon() -> Arc<gpui::Image> {
    static ICON: OnceLock<Arc<gpui::Image>> = OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../../assets/next/icon.png").to_vec(),
        ))
    })
    .clone()
}

fn is_nightly_build() -> bool {
    evb_updater::ReleaseTag::this_build()
        .is_some_and(|tag| tag.channel() == evb_updater::Channel::Nightly)
        || evb_updater::APP_VERSION.contains("-nightly")
}

fn short_commit() -> Option<&'static str> {
    let raw = option_env!("EVB_BUILD_COMMIT")?.trim();
    if raw.is_empty() || raw == "unknown" {
        return None;
    }
    Some(&raw[..raw.len().min(8)])
}

pub struct AboutWindow {
    focus: FocusHandle,
    acknowledgements_focus: FocusHandle,
    close_focus: FocusHandle,
    _settings: Subscription,
}

#[cfg(any(test, not(target_os = "macos")))]
impl AboutWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let settings = cx.observe_global::<Settings>(|_, cx| cx.notify());
        Self {
            focus,
            acknowledgements_focus: cx.focus_handle().tab_stop(true),
            close_focus: cx.focus_handle().tab_stop(true),
            _settings: settings,
        }
    }
}

impl Focusable for AboutWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Opens the small standalone About window centered on the front window's display.
#[cfg(any(test, not(target_os = "macos")))]
pub(super) fn open(cx: &mut App) -> gpui::Task<gpui::Result<gpui::WindowHandle<AboutWindow>>> {
    use crate::ui::chrome::Frame;
    use gpui::{Bounds, SharedString, WindowBounds, WindowOptions, point, size};
    let active = &cx.global::<Settings>().active;
    let scale = active.scale();
    let title: SharedString = active.strings.text("menu.about").to_owned().into();
    let width = px((ABOUT_WIDTH * scale).round());
    let height = px((ABOUT_HEIGHT * scale).round());
    let display = session::front(cx)
        .and_then(|handle| handle.update(cx, |_, window, cx| window.display(cx)).ok())
        .flatten()
        .or_else(|| cx.primary_display());
    let visible = display
        .as_ref()
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(800.))));
    let origin = point(
        visible.origin.x + ((visible.size.width - width) / 2.0).max(px(0.)),
        visible.origin.y + ((visible.size.height - height) / 2.0).max(px(0.)),
    );
    let bounds = Bounds::new(origin, size(width, height));
    let options = Frame::System.window_options(
        title,
        WindowOptions {
            display_id: display.map(|d| d.id()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            is_resizable: false,
            is_minimizable: false,
            app_id: Some(version::Identity::THIS_BUILD.package_name().into()),
            ..Default::default()
        },
    );
    cx.open_window(options, |window, cx| {
        cx.new(|cx| AboutWindow::new(window, cx))
    })
}

impl gpui::Render for AboutWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let s = |v: f32| px(v * scale);
        let strings = &active.strings;

        let title = strings.text("menu.about").to_owned();
        let product_name = version::product_name();
        let mut version_text = strings
            .text("about.version")
            .replace("{version}", evb_updater::APP_VERSION);
        if let Some(commit) = short_commit() {
            version_text.push_str(&format!(" ({commit})"));
        }
        let nightly_label = strings.text("updates.nightly").to_owned();
        let copyright = strings.text("about.copyright").to_owned();
        let acknowledgements_label = strings.text("about.acknowledgementsHeading").to_owned();
        let close_label = strings.text("common.close").to_owned();

        let version_row = div()
            .id("about-window-version")
            .debug_selector(|| "about-window-version".into())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(s(tokens::SPACE_SM))
            .child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                    .line_height(relative(tokens::LINE_HEIGHT_SM))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(version_text),
            )
            .when(is_nightly_build(), |row| {
                row.child(
                    div()
                        .id("about-window-nightly-badge")
                        .debug_selector(|| "about-window-nightly-badge".into())
                        .child(
                            Badge::new(nightly_label)
                                .tone(BadgeTone::Primary)
                                .variant(BadgeVariant::Subtle)
                                .size(BadgeSize::Xs),
                        ),
                )
            });

        let acknowledgements_button = div()
            .id("about-window-acknowledgements")
            .debug_selector(|| "about-window-acknowledgements".into())
            .role(Role::Button)
            .aria_label(acknowledgements_label.clone())
            .track_focus(&self.acknowledgements_focus)
            .keyboard_control(theme)
            .flex()
            .items_center()
            .justify_center()
            .h(s(tokens::CONTROL_HEIGHT_SM))
            .px(s(tokens::SPACE_6XL))
            .rounded(s(tokens::CONTROL_RADIUS))
            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
            .text_color(theme.text)
            .whitespace_nowrap()
            .control_states(theme.raised, false)
            .on_click(|_: &ClickEvent, _, cx| {
                session::show_acknowledgements(cx);
            })
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                    && !event.is_held
                {
                    cx.stop_propagation();
                    session::show_acknowledgements(cx);
                }
            })
            .child(acknowledgements_label);

        let close_button = div()
            .id("about-window-close")
            .debug_selector(|| "about-window-close".into())
            .role(Role::Button)
            .aria_label(close_label.clone())
            .track_focus(&self.close_focus)
            .keyboard_control(theme)
            .flex()
            .items_center()
            .justify_center()
            .h(s(tokens::CONTROL_HEIGHT_SM))
            .px(s(tokens::SPACE_8XL))
            .rounded(s(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.elevated)
            .text_size(s(tokens::TEXT_SIZE_BODY_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .whitespace_nowrap()
            .control_states(theme.raised, false)
            .on_click(|_: &ClickEvent, window, _| {
                window.remove_window();
            })
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                    && !event.is_held
                {
                    cx.stop_propagation();
                    window.remove_window();
                }
            })
            .child(close_label);

        div()
            .id("about-window")
            .debug_selector(|| "about-window".into())
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(&self.focus)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let m = event.keystroke.modifiers;
                if !event.is_held
                    && ((key == "escape" && !m.modified())
                        || (key.eq_ignore_ascii_case("w")
                            && (m.control || m.platform)
                            && !m.alt
                            && !m.shift))
                {
                    cx.stop_propagation();
                    window.remove_window();
                } else if !event.is_held
                    && key.eq_ignore_ascii_case("q")
                    && (m.control || m.platform)
                    && !m.alt
                    && !m.shift
                {
                    cx.stop_propagation();
                    session::quit(cx);
                } else if key == "tab" && !m.control && !m.platform && !m.alt {
                    cx.stop_propagation();
                    if m.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
            })
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .bg(theme.chrome)
            .text_color(theme.text)
            .px(s(tokens::SPACE_12XL))
            .py(s(tokens::SPACE_12XL))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(s(tokens::SPACE_LG))
                    .child(
                        img(app_icon())
                            .size(s(ICON_SIZE))
                            .rounded(s(tokens::RADIUS_2XL)),
                    )
                    .child(
                        div()
                            .id("about-window-title")
                            .debug_selector(|| "about-window-title".into())
                            .heading(1)
                            .aria_label(product_name)
                            .font_family(ui::display_font(cx))
                            .text_size(s(tokens::TEXT_SIZE_TITLE_LG))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.strong)
                            .child(product_name),
                    )
                    .child(version_row)
                    .child(
                        div()
                            .id("about-window-copyright")
                            .debug_selector(|| "about-window-copyright".into())
                            .pt(s(tokens::SPACE_SM))
                            .text_size(s(tokens::TEXT_SIZE_KICKER))
                            .line_height(relative(tokens::LINE_HEIGHT_SM))
                            .text_color(theme.muted)
                            .text_center()
                            .child(copyright),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(tokens::SPACE_SM))
                    .pt(s(tokens::SPACE_6XL))
                    .child(acknowledgements_button)
                    .child(close_button),
            )
    }
}
