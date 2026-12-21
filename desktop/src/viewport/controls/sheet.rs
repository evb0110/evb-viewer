//! One list dialog for Combine and Optimize (M18 piece 3b): a title, a description, keyboard rows with a
//! value each and an optional status line. Every row is reachable with Tab, Up and Down and activated with
//! Enter, Space or a click, as in the crop dialog.
use super::{Dialog, Viewer, text};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, Role, SharedString, Window, div,
    prelude::*, px,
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
        _: &Window,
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
            .track_scroll(&dialog.scroll);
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
        let entity = cx.entity();
        let mut modal = crate::ui::Dialog::new(&dialog.focus, sheet.title)
            .description(sheet.description)
            .width(sheet.width)
            .keyboard(false)
            .on_dismiss(text(cx, "common.close"), move |window, cx| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            })
            .child(list);
        if let Some((line, warning)) = sheet.status {
            modal = modal.child(
                div()
                    .id("sheet-status")
                    .role(if warning { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(line.clone()))
                    .text_color(if warning { theme.warning } else { theme.text })
                    .whitespace_normal()
                    .child(line),
            );
        }
        modal.children(sheet.extra).into_any_element()
    }
}
