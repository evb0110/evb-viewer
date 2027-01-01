//! Shared geometry for controls on either side of the document. Lists and
//! scroll containers keep the full panel width.
use super::{ControlStates as _, Theme, contrast, tokens};
use gpui::{
    AnyElement, BorderStyle, Bounds, Corners, Div, Pixels, Stateful, Window, div, prelude::*, px,
    quad, transparent_black,
};

const COLUMN_WIDTH: f32 = 400.0;

#[derive(Clone, Copy)]
pub struct Column {
    inset: f32,
    pub inner: f32,
    scale: f32,
}

#[derive(Clone, Copy)]
pub enum Divider {
    Top,
    Bottom,
}

impl Column {
    pub fn new(width: f32, scale: f32) -> Self {
        let width = width.min(COLUMN_WIDTH * scale);
        let inset = if width < 220. * scale {
            tokens::SPACE_5XL
        } else {
            tokens::SPACE_12XL
        } * scale;
        // A scrolling column keeps its bar in this space.
        let inset = inset.max(crate::Scrollbar::width());
        Self {
            inset,
            inner: (width - 2. * inset).max(0.),
            scale,
        }
    }

    pub fn element(self) -> Div {
        div()
            .w_full()
            .max_w(px(COLUMN_WIDTH * self.scale))
            .px(px(self.inset))
            .min_w_0()
    }

    /// Full-width wrapper carrying the panel divider, with the limited-width
    /// column inside it so dividers never stop at `COLUMN_WIDTH`.
    pub fn band<E: IntoElement>(
        self,
        theme: &crate::theme::Theme,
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

    pub fn toolbar<E: IntoElement>(
        self,
        theme: &crate::theme::Theme,
        build: impl FnOnce(Div) -> E,
    ) -> Div {
        let gap = px(tokens::SPACE_3XL * self.scale);
        self.band(theme, Divider::Bottom, |column| {
            build(column.flex().flex_wrap().items_center().gap(gap).pb(gap))
        })
        .flex_none()
    }

    pub fn stacked(self) -> bool {
        self.inner < 272. * self.scale
    }

    /// Whether a number field has room for its steppers beside the unit.
    pub fn fits_number(self) -> bool {
        self.inner >= NUMBER_WIDTH * self.scale
    }
}

/// Space for two steppers, a three-digit number and its unit.
pub const NUMBER_WIDTH: f32 = 116.;

/// Size a field or action to its contents, retaining wrapping at the column edge.
pub fn control(child: impl IntoElement) -> Div {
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
pub fn setting_row(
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

pub fn section(theme: &crate::theme::Theme, scale: f32) -> Div {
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

pub fn title(theme: &crate::theme::Theme, scale: f32) -> Div {
    div()
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.strong)
}

/// The list fills the pane independently of the controls above it.
pub fn list(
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

/// What a row of any list is, all at once where it must be. The list makes the text of the row it
/// is at bold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowMark {
    /// The list is at this row: the soft blue fill.
    pub here: bool,
    /// The next command takes this row: a blue line around it.
    pub chosen: bool,
    /// The keys act on this row: a thin ring.
    pub keys: bool,
}

/// How thick the line around a chosen row is.
const CHOSEN: f32 = 2.;

impl RowMark {
    /// How far inside the row the line lies, and its look. In a contrast theme the fill has a thin
    /// frame of its own: the line lies inside that one and is dashed, so a row can show both.
    fn line() -> (f32, BorderStyle) {
        if contrast::active() {
            (2., BorderStyle::Dashed)
        } else {
            (0., BorderStyle::Solid)
        }
    }

    /// The mark of a row that a canvas paints under its picture.
    pub fn paint(self, row: Bounds<Pixels>, theme: &Theme, hovered: bool, window: &mut Window) {
        let corners = |inset: f32| Corners::all(px(tokens::CONTROL_RADIUS - inset));
        theme
            .bar
            .paint(row, corners(0.), self.here.into(), hovered, window);
        if self.chosen {
            let (inset, style) = Self::line();
            window.paint_quad(quad(
                row.inset(px(inset)),
                corners(inset),
                transparent_black(),
                px(CHOSEN),
                theme.primary,
                style,
            ));
        }
    }

    /// The mark of a row that is an element. Its border keeps its place in every state.
    pub fn show(self, row: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
        let (inset, style) = Self::line();
        row.relative()
            .rounded(px(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(transparent_black())
            .control_states(theme.bar, self.here)
            .when(self.keys, |row| row.border_color(theme.primary))
            .when(self.chosen, |row| {
                let line = div()
                    .absolute()
                    .inset(px(inset))
                    .rounded(px(tokens::CONTROL_RADIUS - 1. - inset))
                    .border(px(CHOSEN))
                    .border_color(theme.primary);
                row.child(match style {
                    BorderStyle::Dashed => line.border_dashed(),
                    BorderStyle::Solid => line,
                })
            })
    }
}

/// A row that fills its place in a list where none is chosen.
pub fn row(id: impl Into<gpui::ElementId>, theme: &Theme, here: bool, keys: bool) -> Stateful<Div> {
    let mark = RowMark {
        here,
        keys,
        chosen: false,
    };
    let row = div().id(id).size_full().min_w_0().flex().overflow_hidden();
    mark.show(row, theme)
}
