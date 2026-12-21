//! Stable's `AppTooltip` on the library's tooltip: the label, then the
//! shortcut in the muted colour, with an optional muted second line for
//! disabled reasons.
//!
//! Hover tooltips use Stable's 400 ms delay (`TOOLTIP_DELAY`), suppress
//! themselves while any menu is open or dismissed by Escape, and work on
//! disabled controls too. Keyboard-focused controls can additionally render
//! `focus_tooltip_overlay` so tooltips appear on keyboard focus as well.

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Edges, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, Styled as _, Window, anchored, deferred, div,
    point, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, tooltip::Tooltip};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Stable's tooltip delay (400 ms).
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(400);

/// Stable's `--app-tooltip-max-inline-size` (22rem).
const MAX_WIDTH: f32 = 352.;

/// Paint priority for keyboard-focus tooltips (below menus at 100).
const FOCUS_TOOLTIP_PRIORITY: usize = 95;

static DISMISSED: AtomicBool = AtomicBool::new(false);

/// Hides active tooltips (called on Escape, press, or scroll).
#[allow(dead_code)]
pub fn dismiss_active_tooltips() {
    DISMISSED.store(true, Ordering::Relaxed);
}

/// Re-arms tooltips when pointer hover or keyboard focus moves to a new target.
#[allow(dead_code)]
pub fn arm_tooltips() {
    DISMISSED.store(false, Ordering::Relaxed);
}

/// Whether tooltips are currently suppressed by Escape/press dismissal.
#[allow(dead_code)]
pub fn is_dismissed() -> bool {
    DISMISSED.load(Ordering::Relaxed)
}

pub(crate) fn tooltip_body(
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .max_w(px(MAX_WIDTH))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().min_w_0().whitespace_normal().child(label))
                .when(!shortcut.is_empty(), |tip| {
                    tip.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(shortcut),
                    )
                }),
        )
        .when(!detail.is_empty(), |tip| {
            tip.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .whitespace_normal()
                    .child(detail),
            )
        })
        .into_any_element()
}

/// The tooltip builder for `label` and its `shortcut` (empty for none), both
/// as the user reads them.
pub fn tooltip(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    tooltip_with_detail(label, shortcut, "")
}

/// The tooltip builder for `label`, optional `shortcut`, and optional muted
/// `detail` (for example, a disabled reason).
pub fn tooltip_with_detail(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let (label, shortcut, detail) = (label.into(), shortcut.into(), detail.into());
    move |window, cx| {
        if super::menu::any_open() || is_dismissed() {
            return cx.new(|_| Hidden).into();
        }
        let (label, shortcut, detail) = (label.clone(), shortcut.clone(), detail.clone());
        Tooltip::element(move |_, cx| {
            tooltip_body(label.clone(), shortcut.clone(), detail.clone(), cx)
        })
        .build(window, cx)
    }
}

/// Renders a keyboard-focus tooltip anchored cleanly beneath `bounds`, clamped
/// inside the window, suppressed while any menu is open or dismissed.
#[allow(dead_code)]
pub fn focus_tooltip_overlay(
    label: SharedString,
    shortcut: SharedString,
    detail: SharedString,
    bounds: Bounds<Pixels>,
    cx: &App,
) -> Option<AnyElement> {
    if super::menu::any_open() || is_dismissed() {
        return None;
    }
    let theme = cx.theme();
    let position = point(bounds.left(), bounds.bottom() + px(6.));
    Some(
        deferred(
            anchored()
                .position(position)
                .snap_to_window_with_margin(Edges::all(px(8.)))
                .child(
                    div()
                        .id("focus-tooltip")
                        .px_2p5()
                        .py_1()
                        .rounded(px(super::tokens::RADIUS_MD))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .text_xs()
                        .shadow_md()
                        .child(tooltip_body(label, shortcut, detail, cx)),
                ),
        )
        .with_priority(FOCUS_TOOLTIP_PRIORITY)
        .into_any_element(),
    )
}

/// Nothing: a tooltip under an open menu or dismissed by Escape.
struct Hidden;

impl Render for Hidden {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}
