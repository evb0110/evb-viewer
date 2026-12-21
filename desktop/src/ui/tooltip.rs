//! Stable's `AppTooltip` on the library's tooltip: the label, then the
//! shortcut in the muted colour.
//!
//! `element.tooltip(ui::tooltip(label, shortcut))` on any stateful element.

use gpui::{
    AnyView, App, AppContext as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, tooltip::Tooltip};

/// Stable's `--app-tooltip-max-inline-size` (22rem).
const MAX_WIDTH: f32 = 352.;

/// The tooltip builder for `label` and its `shortcut` (empty for none), both
/// as the user reads them.
pub fn tooltip(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let (label, shortcut) = (label.into(), shortcut.into());
    move |window, cx| {
        if super::menu::any_open() {
            return cx.new(|_| Hidden).into();
        }
        let (label, shortcut) = (label.clone(), shortcut.clone());
        Tooltip::element(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            div()
                .flex()
                .items_center()
                .gap_2()
                .max_w(px(MAX_WIDTH))
                .child(div().min_w_0().whitespace_normal().child(label.clone()))
                .when(!shortcut.is_empty(), |tip| {
                    tip.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(shortcut.clone()),
                    )
                })
                .into_any_element()
        })
        .build(window, cx)
    }
}

/// Nothing: a tooltip under an open menu.
struct Hidden;

impl Render for Hidden {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}
