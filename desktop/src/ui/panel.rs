//! Shared geometry for controls on either side of the document. Lists and
//! scroll containers keep the full panel width.
use super::tokens;
use gpui::{AnyElement, Div, div, prelude::*, px};

pub(crate) const INSET: f32 = tokens::SPACE_12XL;
pub(crate) const COLUMN_WIDTH: f32 = 400.0;

pub(crate) fn column(scale: f32) -> Div {
    div()
        .w_full()
        .max_w(px(COLUMN_WIDTH * scale))
        .px(px(INSET * scale))
        .min_w_0()
}

/// Size a field or action to its contents, retaining wrapping at the column edge.
pub(crate) fn control(child: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .min_w_0()
        .child(div().max_w_full().child(child))
}

/// Shared row layout for short label + control pairs (Rotation, linked Margins):
/// places label and control side by side when there is room, and stacks the label
/// above the control when `stacked` is true (Stable `.scan-cleanup-row` / `< 19rem`).
pub(crate) fn setting_row(
    stacked: bool,
    label: AnyElement,
    control: AnyElement,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    if stacked {
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_MD))
            .child(label)
            .child(control)
            .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(div().min_w_0().child(label))
            .child(control)
            .into_any_element()
    }
}

pub(crate) fn section(theme: &crate::shell::theme::Theme, scale: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .pt(px(tokens::SPACE_10XL * scale))
        .border_t_1()
        .border_color(theme.border)
        .gap(px(tokens::SPACE_3XL * scale))
}

pub(crate) fn title(theme: &crate::shell::theme::Theme, scale: f32) -> Div {
    div()
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.strong)
}
