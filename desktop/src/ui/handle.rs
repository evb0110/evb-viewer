//! The one owner for draggable handles on pages and floating frames: look, catching size,
//! hover feedback, and direction-to-resize-cursor mapping.
use crate::ui::tokens;
use gpui::{
    BorderStyle, Bounds, Corners, CursorStyle, Div, Edges, ElementId, Hsla, Pixels, Point,
    Stateful, Window, div, point, prelude::*, px, quad, rgba, size,
};

/// Visual box handle width/height, matching annotation selection handles (`10 px`).
pub const SIZE: f32 = tokens::SPACE_6XL;
/// Visual box handle corner radius (`2 px`).
pub const RADIUS: f32 = 2.0;
/// Visual handle border thickness (`1 px`).
pub const BORDER: f32 = 1.0;
/// Pointer catching width/height centered on a handle (`18 px`).
pub const CATCH: f32 = 18.0;
/// Pointer catching half-extent from a handle center (`9 px`).
pub const CATCH_RADIUS: f32 = CATCH * 0.5;
/// Rest fill colour for handles (crisp paper white for contrast on documents and dark chrome).
pub const FILL_RGBA: u32 = tokens::LIGHT.bg;

/// Rest fill colour for handles.
pub fn rest_fill() -> Hsla {
    rgba(FILL_RGBA).into()
}

/// Visual bounds (`SIZE × SIZE`) centered on `center`.
pub fn bounds(center: Point<Pixels>) -> Bounds<Pixels> {
    let half = px(SIZE * 0.5);
    Bounds::from_corners(center - point(half, half), center + point(half, half))
}

/// Catching bounds (`CATCH × CATCH`) centered on `center`.
pub fn catch_bounds(center: Point<Pixels>) -> Bounds<Pixels> {
    let half = px(CATCH_RADIUS);
    Bounds::from_corners(center - point(half, half), center + point(half, half))
}

/// Whether `pointer` falls inside the handle's catching area around `center`.
pub fn hits(center: Point<Pixels>, pointer: Point<Pixels>) -> bool {
    let dx = f32::from(pointer.x - center.x);
    let dy = f32::from(pointer.y - center.y);
    dx.hypot(dy) <= CATCH_RADIUS
}

/// Maps a handle's screen-space movement vector `(dx, dy)` to the nearest resize cursor
/// (horizontal, vertical, or either diagonal).
pub fn resize_cursor(dx: f32, dy: f32) -> CursorStyle {
    let eighths = dy.atan2(dx) / std::f32::consts::FRAC_PI_4;
    match (eighths.round() as i32).rem_euclid(4) {
        0 => CursorStyle::ResizeLeftRight,
        1 => CursorStyle::ResizeUpLeftDownRight,
        2 => CursorStyle::ResizeUpDown,
        _ => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// Paints a single box handle centered on `center` in canvas paint passes.
/// At rest: white fill with a 1 px border in `accent`.
/// Hovered / active: filled in `accent` with the same 1 px border and fixed geometry.
pub fn paint(window: &mut Window, center: Point<Pixels>, accent: Hsla, hovered: bool) {
    let raw = bounds(center);
    let snapped = Bounds::new(
        window.pixel_snap_point(raw.origin),
        size(window.pixel_snap(px(SIZE)), window.pixel_snap(px(SIZE))),
    );
    let fill = if hovered { accent } else { rest_fill() };
    window.paint_quad(quad(
        snapped,
        Corners::all(px(RADIUS)),
        fill,
        Edges::all(px(BORDER)),
        accent,
        BorderStyle::Solid,
    ));
}

/// Renders an element-based box handle centered on `center` (relative to `origin`), with the
/// shared `CATCH × CATCH` catching area, `SIZE × SIZE` visual square, hover state, and cursor.
pub fn element(
    id: impl Into<ElementId>,
    center: Point<Pixels>,
    origin: Point<Pixels>,
    cursor: CursorStyle,
    accent: Hsla,
) -> Stateful<Div> {
    let catch = catch_bounds(center);
    let offset = catch.origin - origin;
    let fill = rest_fill();
    div()
        .id(id)
        .group("ui-handle")
        .absolute()
        .left(offset.x)
        .top(offset.y)
        .size(px(CATCH))
        .flex()
        .items_center()
        .justify_center()
        .cursor(cursor)
        .child(
            div()
                .size(px(SIZE))
                .rounded(px(RADIUS))
                .bg(fill)
                .border_1()
                .border_color(accent)
                .group_hover("ui-handle", move |s| s.bg(accent)),
        )
}

/// Renders the circular visual dot inside a `CATCH × CATCH` rotation handle, sharing the same
/// rest fill, 1 px accent border, visual size, and hover state as box handles.
pub fn rotate_visual(accent: Hsla) -> Div {
    div()
        .size(px(SIZE))
        .rounded_full()
        .bg(rest_fill())
        .border_1()
        .border_color(accent)
        .group_hover("ui-handle-rotate", move |s| s.bg(accent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, canvas};

    #[test]
    fn handle_spec_and_cursors_cover_all_eight_directions() {
        assert_eq!(SIZE, tokens::SPACE_6XL);
        assert_eq!(RADIUS, 2.0);
        assert_eq!(BORDER, 1.0);
        assert_eq!(CATCH, 18.0);
        assert_eq!(FILL_RGBA, tokens::LIGHT.bg);

        let b = bounds(point(px(100.0), px(50.0)));
        assert_eq!(b.origin, point(px(95.0), px(45.0)));
        assert_eq!(b.size, size(px(10.0), px(10.0)));

        let c = catch_bounds(point(px(100.0), px(50.0)));
        assert_eq!(c.origin, point(px(91.0), px(41.0)));
        assert_eq!(c.size, size(px(18.0), px(18.0)));

        assert!(hits(point(px(100.0), px(50.0)), point(px(109.0), px(50.0))));
        assert!(!hits(
            point(px(100.0), px(50.0)),
            point(px(109.5), px(50.0))
        ));

        // All 8 cardinal/diagonal directions plus rotated angles map through one function.
        let cases = [
            (1.0, 0.0, CursorStyle::ResizeLeftRight),
            (-1.0, 0.0, CursorStyle::ResizeLeftRight),
            (0.0, 1.0, CursorStyle::ResizeUpDown),
            (0.0, -1.0, CursorStyle::ResizeUpDown),
            (1.0, 1.0, CursorStyle::ResizeUpLeftDownRight),
            (-1.0, -1.0, CursorStyle::ResizeUpLeftDownRight),
            (1.0, -1.0, CursorStyle::ResizeUpRightDownLeft),
            (-1.0, 1.0, CursorStyle::ResizeUpRightDownLeft),
            (0.95, 0.15, CursorStyle::ResizeLeftRight),
            (0.8, 0.6, CursorStyle::ResizeUpLeftDownRight),
            (0.15, 0.95, CursorStyle::ResizeUpDown),
            (-0.7, 0.7, CursorStyle::ResizeUpRightDownLeft),
        ];
        for (dx, dy, expected) in cases {
            assert_eq!(resize_cursor(dx, dy), expected, "({dx}, {dy})");
        }
    }

    #[gpui::test]
    fn handle_elements_and_painted_handles_share_catching_size_and_look(cx: &mut TestAppContext) {
        struct HandleStage {
            accent: Hsla,
        }
        impl Render for HandleStage {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let accent = self.accent;
                div()
                    .size_full()
                    .relative()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                paint(window, point(px(40.0), px(40.0)), accent, false);
                                paint(window, point(px(80.0), px(40.0)), accent, true);
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        element(
                            "box-handle",
                            point(px(120.0), px(40.0)),
                            Point::default(),
                            resize_cursor(1.0, 1.0),
                            accent,
                        )
                        .debug_selector(|| "box-handle".into()),
                    )
                    .child(
                        div()
                            .id("rot-handle")
                            .debug_selector(|| "rot-handle".into())
                            .group("ui-handle-rotate")
                            .absolute()
                            .left(px(160.0 - CATCH_RADIUS))
                            .top(px(40.0 - CATCH_RADIUS))
                            .size(px(CATCH))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(rotate_visual(accent)),
                    )
            }
        }

        let accent: Hsla = rgba(tokens::LIGHT.primary).into();
        let (_, cx) = cx.add_window_view(|_, _| HandleStage { accent });
        cx.simulate_resize(size(px(300.0), px(120.0)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        for (selector, center) in [
            ("box-handle", point(px(120.0), px(40.0))),
            ("rot-handle", point(px(160.0), px(40.0))),
        ] {
            let b = cx.debug_bounds(selector).expect(selector);
            assert_eq!(b.size, size(px(CATCH), px(CATCH)), "{selector}");
            assert_eq!(b.center(), center, "{selector}");
        }
    }
}
