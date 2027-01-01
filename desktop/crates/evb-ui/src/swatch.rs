//! The one swatch of a colour that can be chosen: fill, thin border, the slash of "no colour",
//! the check of the chosen one, hover and keyboard focus. Nothing is drawn outside it except
//! the keyboard's ring, so choosing never moves or grows anything.
use super::tokens;
use crate::theme::Theme;
use gpui::{
    AnyElement, BoxShadow, Div, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    PathBuilder, Pixels, Rgba, Stateful, Styled, canvas, div, point, prelude::FluentBuilder, px,
    svg,
};

/// A swatch of `size`, round unless the caller says otherwise. `fill` is `None` for "no colour".
/// The caller adds the role, the label and what a click does, and its focus handle if it has
/// one: the ring then shows only while the keyboard is in use.
pub fn swatch(
    id: impl Into<ElementId>,
    fill: Option<Hsla>,
    chosen: bool,
    size: Pixels,
    theme: Theme,
) -> Stateful<Div> {
    let selector = match fill {
        Some(fill) => {
            let rgb = Rgba::from(fill);
            let byte = |c: f32| (c * 255.).round() as u8;
            format!("{:02x}{:02x}{:02x}", byte(rgb.r), byte(rgb.g), byte(rgb.b))
        }
        None => "none".into(),
    };
    let mark = chosen.then(|| {
        div()
            .debug_selector(move || format!("swatch-check-{selector}"))
            .flex_none()
            .child(
                svg()
                    .path("ph:check")
                    .size(size * 0.6)
                    .text_color(fill.map_or(theme.text, check_color)),
            )
            .into_any_element()
    });
    let mark = mark.or_else(|| fill.is_none().then(|| slash(theme.muted, size / 18.)));
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(size)
        .rounded_full()
        .border_1()
        .border_color(theme.swatch_border)
        .overflow_hidden()
        .when_some(fill, |el, fill| el.bg(fill))
        .hover(move |style| style.border_color(theme.muted))
        .focus_visible(move |style| style.shadow(focus_ring(theme)))
        .children(mark)
}

/// The keyboard's ring, for a swatch highlighted without holding the focus itself.
pub fn focus_ring(theme: Theme) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), theme.chrome).spread_radius(px(1.)),
        BoxShadow::new(px(0.), px(0.), theme.primary).spread_radius(px(3.)),
    ]
}

/// White where it stands out enough on `fill` (WCAG's 3:1 for graphics), else near black.
fn check_color(fill: Hsla) -> Hsla {
    let rgba = Rgba::from(fill);
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b);
    if 1.05 / (luminance + 0.05) >= 3. {
        gpui::white()
    } else {
        gpui::rgba(tokens::LIGHT.text_highlighted).into()
    }
}

/// "No colour", for a control that is not a swatch itself.
pub fn slash(color: Hsla, stroke: Pixels) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if bounds.size.width <= px(2.) || bounds.size.height <= px(2.) {
                return;
            }
            let inset = px(2.5);
            let mut builder = PathBuilder::stroke(stroke);
            builder.move_to(point(bounds.left() + inset, bounds.bottom() - inset));
            builder.line_to(point(bounds.right() - inset, bounds.top() + inset));
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_reads_on_light_and_dark_colours() {
        let white: Hsla = gpui::white();
        let ink: Hsla = gpui::rgba(tokens::LIGHT.text_highlighted).into();
        for (fill, expected) in [
            (0xffffff, ink),
            (0xffd400, ink),
            (0xf59e0b, ink),
            (0x000000, white),
            (0x111827, white),
            (0xef4444, white),
            (0x3b82f6, white),
        ] {
            assert_eq!(check_color(gpui::rgb(fill).into()), expected, "{fill:06x}");
        }
    }
}
