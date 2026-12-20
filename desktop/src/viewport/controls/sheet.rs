//! One list dialog for Combine and Optimize (M18 piece 3b): a title, a description, keyboard rows with a
//! value each and an optional status line. Every row is reachable with Tab, Up and Down and activated with
//! Enter, Space or a click, as in the crop dialog.
use super::{Dialog, Viewer};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, Role, SharedString, Window, div,
    prelude::*, px, rgba,
};

pub(super) struct Sheet {
    pub title: String,
    pub description: String,
    /// Label and value of each row.
    pub rows: Vec<(String, String)>,
    /// A line under the rows: progress, a result or why nothing was made.
    pub status: Option<(String, bool)>,
    /// Anything shown under the status line, such as a preview.
    pub extra: Option<AnyElement>,
    /// The panel's width in points before UI scale.
    pub width: f32,
}

impl Viewer {
    pub(super) fn sheet_overlay(
        &self,
        dialog: &Dialog,
        sheet: Sheet,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let scale = settings.active.scale();
        let mut list = div()
            .id("sheet-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(420. * scale))
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .track_focus(&dialog.focus);
        for (index, (label, value)) in sheet.rows.into_iter().enumerate() {
            let selected = index == dialog.selected;
            list = list.child(
                div()
                    .id(("sheet-row", index))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{label} {value}")))
                    .aria_selected(selected)
                    .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                    .flex()
                    .justify_between()
                    .items_center()
                    .rounded_md()
                    .px_2()
                    .py_2()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .child(div().min_w_0().whitespace_normal().child(label))
                    .child(div().flex_none().text_color(theme.primary).child(value))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = index;
                        }
                        viewer.activate_row(index, 1, window, cx)
                    })),
            );
        }
        let mut panel = div()
            .id(&dialog.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(sheet.title.clone()))
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .shadow_lg()
            .gap_2()
            .p_3()
            .text_size(px(14. * scale))
            .w(px(
                (sheet.width * scale).min(f32::from(window.viewport_size().width) - 24.)
            ))
            // Never taller than the window: a long sheet scrolls inside itself.
            .max_h(px(f32::from(window.viewport_size().height) - 24.))
            .overflow_y_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().text_lg().child(sheet.title))
            .child(
                div()
                    .text_sm()
                    .whitespace_normal()
                    .text_color(theme.muted)
                    .child(sheet.description),
            )
            .child(list);
        if let Some((line, warning)) = sheet.status {
            panel = panel.child(
                div()
                    .id("sheet-status")
                    .role(if warning { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(line.clone()))
                    .text_color(if warning { theme.warning } else { theme.text })
                    .whitespace_normal()
                    .child(line),
            );
        }
        if let Some(extra) = sheet.extra {
            panel = panel.child(extra);
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x141c254f))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    viewer.dismiss(window, cx);
                }),
            )
            .child(panel)
            .into_any_element()
    }
}
