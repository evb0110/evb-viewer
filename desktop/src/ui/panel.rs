//! Shared geometry for controls on either side of the document. Lists and
//! scroll containers keep the full panel width.
use super::tokens;
use gpui::{AnyElement, Div, div, prelude::*, px};

const COLUMN_WIDTH: f32 = 400.0;

#[derive(Clone, Copy)]
pub(crate) struct Column {
    inset: f32,
    pub(crate) inner: f32,
    scale: f32,
}

#[derive(Clone, Copy)]
pub(crate) enum Divider {
    Top,
    Bottom,
}

impl Column {
    pub(crate) fn new(width: f32, scale: f32) -> Self {
        let width = width.min(COLUMN_WIDTH * scale);
        let inset = if width < 220. * scale {
            tokens::SPACE_5XL
        } else {
            tokens::SPACE_12XL
        } * scale;
        Self {
            inset,
            inner: (width - 2. * inset).max(0.),
            scale,
        }
    }

    pub(crate) fn element(self) -> Div {
        div()
            .w_full()
            .max_w(px(COLUMN_WIDTH * self.scale))
            .px(px(self.inset))
            .min_w_0()
    }

    /// Full-width wrapper carrying the panel divider, with the limited-width
    /// column inside it so dividers never stop at `COLUMN_WIDTH`.
    pub(crate) fn band<E: IntoElement>(
        self,
        theme: &crate::shell::theme::Theme,
        divider: Divider,
        build: impl FnOnce(Div) -> E,
    ) -> Div {
        let band = div()
            .w_full()
            .min_w_0()
            .border_color(theme.border)
            .child(build(self.element()));
        match divider {
            Divider::Top => band.border_t_1(),
            Divider::Bottom => band.border_b_1(),
        }
    }

    pub(crate) fn toolbar<E: IntoElement>(
        self,
        theme: &crate::shell::theme::Theme,
        build: impl FnOnce(Div) -> E,
    ) -> Div {
        let gap = px(tokens::SPACE_3XL * self.scale);
        self.band(theme, Divider::Bottom, |column| {
            build(column.flex().flex_wrap().items_center().gap(gap).pb(gap))
        })
        .flex_none()
    }

    pub(crate) fn stacked(self) -> bool {
        self.inner < 272. * self.scale
    }

    pub(crate) fn number(
        self,
        field: super::number_field::NumberFieldElement,
    ) -> super::number_field::NumberFieldElement {
        field.tight_steppers(self.inner < NUMBER_WIDTH * self.scale)
    }
}

/// Space for two steppers, a three-digit number and its unit.
pub(crate) const NUMBER_WIDTH: f32 = 116.;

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

/// The list fills the pane independently of the controls above it.
pub(crate) fn list(
    id: &'static str,
    scroll: &gpui::ScrollHandle,
    content: impl IntoElement,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_1()
        .min_h_0()
        .px(px(15.))
        .child(content)
        .map(|d| super::scroll_area(d, scroll))
}

/// Keep the outline in the layout even when focus or selection changes.
pub(crate) fn row(
    id: impl Into<gpui::ElementId>,
    theme: &crate::shell::theme::Theme,
    selected: bool,
    focused: bool,
) -> gpui::Stateful<Div> {
    use super::ControlStates as _;
    div()
        .id(id)
        .size_full()
        .min_w_0()
        .flex()
        .overflow_hidden()
        .rounded(px(tokens::CONTROL_RADIUS))
        .border_1()
        .border_color(gpui::transparent_black())
        .control_states(theme.bar, selected)
        .when(focused, |row| row.border_color(theme.primary))
}
