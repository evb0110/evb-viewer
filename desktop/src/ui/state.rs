//! The one look of a control's state. Gray is now: the pointer is on it, it is pressed, or its
//! menu is open. Blue is on: it stays that way until it is changed, with blue ink and a quiet
//! soft blue fill. In a contrast theme it also gets a thin inset frame.
//!
//! The current row of a list and the current page are "on" too: one soft blue shape in
//! round corners with bold blue text, never a stripe.
use super::{contrast, tokens::Palette};
use crate::shell::theme::Theme;
use gpui::{
    BorderStyle, Bounds, BoxShadow, Corners, Hsla, Pixels, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, prelude::FluentBuilder, px, quad, rgba,
};

/// The state colours on one surface: `Theme::bar`, `strip`, `raised` or `row`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StateColors {
    pub hover: Hsla,
    pub pressed: Hsla,
    pub on: Hsla,
    pub on_hover: Hsla,
    /// The ink of what is on.
    pub on_ink: Hsla,
    /// A contrast theme has too few colours to tell the fills apart: a thin line around what
    /// is on does it there. Drawn inside, so nothing moves.
    frame: Option<Hsla>,
    hover_ink: Option<Hsla>,
}

/// What a control shows while nobody touches it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Held {
    #[default]
    Off,
    /// Its menu or popover is open.
    Open,
    On,
}

impl From<bool> for Held {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

impl StateColors {
    fn new([hover, pressed, on, on_hover]: [u32; 4], palette: &Palette) -> Self {
        let color = |value: u32| -> Hsla { rgba(value).into() };
        // In a contrast theme, a surface with a stronger pressed fill (such as `row_pressed`
        // at 0.28) falls back to `text` when the system highlight cannot read 4.5:1 on it.
        let on_ink = if contrast::active()
            && [hover, pressed, on, on_hover]
                .into_iter()
                .any(|bg| contrast::ratio(palette.primary, bg) < 4.5)
        {
            palette.text
        } else {
            palette.primary
        };
        Self {
            hover: color(hover),
            pressed: color(pressed),
            on: color(on),
            on_hover: color(on_hover),
            on_ink: color(on_ink),
            frame: contrast::active().then(|| color(on_ink)),
            hover_ink: None,
        }
    }

    /// The toolbar, panels, pages of settings: everything on the window's own surface.
    pub fn bar(p: &Palette) -> Self {
        let fills = [
            p.state_bar_hover,
            p.state_bar_pressed,
            p.state_bar_on,
            p.state_bar_on_hover,
        ];
        Self::new(fills, p)
    }

    /// The strip of tabs.
    pub fn strip(p: &Palette) -> Self {
        let fills = [
            p.state_strip_hover,
            p.state_strip_pressed,
            p.state_strip_on,
            p.state_strip_on_hover,
        ];
        Self::new(fills, p)
    }

    /// Menus, popovers, dialogs and cards.
    pub fn raised(p: &Palette) -> Self {
        let fills = [
            p.state_raised_hover,
            p.state_raised_pressed,
            p.state_raised_on,
            p.state_raised_on_hover,
        ];
        Self::new(fills, p)
    }

    /// A control inside a row that has states itself: it shows on every one of them.
    pub fn row(p: &Palette) -> Self {
        let fills = [
            p.state_row_hover,
            p.state_row_pressed,
            p.state_row_on,
            p.state_row_on_hover,
        ];
        Self::new(fills, p)
    }

    /// A control on a tinted note header: hover and pressed darken the header so
    /// both normal and delete icons stay readable in either mode.
    pub fn note_header(dark: bool, p: &Palette) -> Self {
        if contrast::active() {
            return Self::row(p);
        }
        let (hover, pressed) = if dark {
            (0x00000078, 0x000000b4)
        } else {
            (0x00000012, 0x00000022)
        };
        Self::new([hover, pressed, hover, pressed], p)
    }

    /// The text and icon take `ink` under the pointer.
    pub fn lifting(mut self, ink: Hsla) -> Self {
        self.hover_ink = Some(ink);
        self
    }

    /// The fill of a control nobody touches.
    pub fn rest(self, held: Held) -> Option<Hsla> {
        match held {
            Held::Off => None,
            Held::Open => Some(self.pressed),
            Held::On => Some(self.on),
        }
    }

    fn under_pointer(self, held: Held) -> Hsla {
        match held {
            Held::Off => self.hover,
            Held::Open => self.pressed,
            Held::On => self.on_hover,
        }
    }

    /// The fill of a row that a canvas paints under its picture.
    pub fn paint(
        self,
        bounds: Bounds<Pixels>,
        corners: Corners<Pixels>,
        held: Held,
        hovered: bool,
        window: &mut Window,
    ) {
        let fill = if hovered {
            Some(self.under_pointer(held))
        } else {
            self.rest(held)
        };
        let Some(fill) = fill else { return };
        let line = self.frame.filter(|_| held == Held::On);
        window.paint_quad(quad(
            bounds,
            corners,
            fill,
            px(if line.is_some() { 1. } else { 0. }),
            line.unwrap_or_else(gpui::transparent_black),
            BorderStyle::Solid,
        ));
    }

    /// The look of what is on, for an element that takes no pointer itself.
    pub fn mark_on<E: Styled>(self, el: E) -> E {
        let el = el.bg(self.on).text_color(self.on_ink);
        match self.frame {
            Some(line) => el.shadow(vec![
                BoxShadow::new(px(0.), px(0.), line)
                    .spread_radius(px(1.))
                    .inset(),
            ]),
            None => el,
        }
    }
}

/// The keyboard's one ring. It lies inside the control over every state, so it moves nothing and
/// no scroll area cuts it off. On a solid fill, which may be as blue as the ring, a second line
/// in the `ink` of the control shows it.
pub fn focus_ring(theme: Theme, scale: f32, ink: Option<Hsla>) -> Vec<BoxShadow> {
    let line = |color, width| {
        BoxShadow::new(px(0.), px(0.), color)
            .spread_radius(px(width * scale))
            .inset()
    };
    let inner = ink.map(|ink| line(ink, 4.));
    inner.into_iter().chain([line(theme.primary, 2.)]).collect()
}

/// Every control draws its states through this, after its own colours. The keyboard's ring is
/// [`focus_ring`] and lies over all of them.
pub trait ControlStates: StatefulInteractiveElement + Styled + FluentBuilder {
    fn control_states(self, colors: StateColors, held: impl Into<Held>) -> Self {
        self.control_states_in_group(colors, held, None)
    }

    /// Include a toolbar button's extra hit area in the same hover and press states.
    fn control_states_in_group(
        self,
        colors: StateColors,
        held: impl Into<Held>,
        group: Option<gpui::SharedString>,
    ) -> Self {
        let held = held.into();
        let touched = move |style: StyleRefinement, fill| {
            let style = style.bg(fill);
            match colors.hover_ink.filter(|_| held != Held::On) {
                Some(ink) => style.text_color(ink),
                None => style,
            }
        };
        self.map(|el| match held {
            Held::On => colors.mark_on(el),
            _ => el.when_some(colors.rest(held), |el, fill| el.bg(fill)),
        })
        .when_some(group, |el, group| {
            el.group_hover(group.clone(), |style| {
                touched(style, colors.under_pointer(held))
            })
            .group_active(group, |style| touched(style, colors.pressed))
        })
        .hover(|style| touched(style, colors.under_pointer(held)))
        .active(|style| touched(style, colors.pressed))
    }
}

impl ControlStates for gpui::Stateful<gpui::Div> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shell::{settings::Settings, theme::Theme},
        ui::{
            IconButton,
            contrast::{ratio, set, tests::THEMES},
        },
    };
    use gpui::{
        Background, Context, IntoElement, Modifiers, MouseButton, ParentElement, Render, Rgba,
        TestAppContext, div,
    };

    /// `top` as it shows over the opaque `under`, as 0xRRGGBBAA.
    fn over(top: Hsla, under: Hsla) -> u32 {
        let (top, under) = (Rgba::from(top), Rgba::from(under));
        let mix = |t: f32, u: f32| ((t * top.a + u * (1. - top.a)) * 255.).round() as u8;
        u32::from_be_bytes([
            mix(top.r, under.r),
            mix(top.g, under.g),
            mix(top.b, under.b),
            0xff,
        ])
    }

    fn fills(states: StateColors) -> [(&'static str, Hsla); 4] {
        [
            ("hover", states.hover),
            ("pressed", states.pressed),
            ("on", states.on),
            ("on, hover", states.on_hover),
        ]
    }

    /// Every theme: light, dark and the system's contrast themes.
    fn each_theme(cx: &mut TestAppContext, mut check: impl FnMut(Theme, bool, &str)) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            for colors in [None].into_iter().chain(THEMES.map(Some)) {
                set(colors, cx);
                for dark in [false, true] {
                    check(
                        Theme::new(dark),
                        dark,
                        &format!("dark: {dark}, {colors:x?}"),
                    );
                }
            }
            set(None, cx);
        });
    }

    #[gpui::test]
    fn ink_and_ring_read_on_every_state_in_every_theme(cx: &mut TestAppContext) {
        use crate::ui::choice::{Badge, BadgeTone, BadgeVariant};

        let mut failures = Vec::new();
        each_theme(cx, |theme, dark, name| {
            let palette = contrast::palette(dark);
            let matched = contrast::search_match(dark);
            for (role, ink, fill) in [
                ("primary", palette.primary_fg, palette.primary),
                ("primary hover", palette.primary_fg, palette.primary_hover),
                ("danger", palette.text_inverted, palette.error),
            ] {
                let found = ratio(ink, fill);
                if found < 4.5 {
                    failures.push(format!("{role}: {found:.3}, {name}"));
                }
            }
            let badges = [
                Badge::new("Default").colors(dark),
                Badge::new("Default")
                    .variant(BadgeVariant::Soft)
                    .colors(dark),
                Badge::new("Size").tone(BadgeTone::Neutral).colors(dark),
            ];
            // Note headers mix the chosen pigment into the window. Black and
            // white bound every channel, including for a custom note colour.
            for accent in [[0; 3], [255; 3]] {
                let note = Theme::note(dark, Some(accent));
                for fill in [note.button_bg, theme.row.hover, theme.row.pressed] {
                    let bg = note.title_bg.blend(fill);
                    let found = ratio(over(note.button_fg, bg), over(bg, theme.chrome));
                    if found < 3. {
                        failures.push(format!("note button: {found:.3}, {name}"));
                    }
                }
            }
            let surfaces = [
                ("bar", theme.bar, theme.chrome),
                ("strip", theme.strip, theme.tab_bar),
                ("raised", theme.raised, theme.overlay),
            ];
            for (surface, states, base) in surfaces {
                for (state, fill) in [("rest", base)].into_iter().chain(fills(states)) {
                    let bg = base.blend(fill);
                    let mut check = |role: &str, ink: Hsla, bg: Hsla, minimum: f32| {
                        let found = ratio(over(ink, bg), over(bg, base));
                        if found < minimum {
                            failures.push(format!("{surface} {state} {role}: {found:.3}, {name}"));
                        }
                    };
                    for (role, ink) in [
                        ("text", theme.text),
                        ("title", theme.strong),
                        ("metadata", theme.muted),
                        ("placeholder", theme.dimmed),
                        ("accent", theme.primary),
                        ("selected", states.on_ink),
                        ("warning", theme.warning),
                        ("error", theme.error),
                        ("success", theme.success),
                        ("information", theme.info),
                    ] {
                        check(role, ink, bg, 4.5);
                    }
                    check("scroll thumb", rgba(palette.scrollbar_thumb).into(), bg, 3.);
                    check(
                        "hovered thumb",
                        rgba(palette.scrollbar_thumb_hover).into(),
                        bg,
                        3.,
                    );
                    check("focus ring", theme.primary, bg, 3.);
                    check("icon", theme.text.opacity(0.86), bg, 3.);
                    if let Some(frame) = states.frame {
                        check("selection frame", frame, bg, 3.);
                    }
                    if surface == "raised" {
                        check("radio dot", theme.chrome, theme.primary, 3.);
                        check("radio edge", theme.strong_border, bg, 3.);
                        check("field edge", rgba(palette.field_border).into(), bg, 3.);
                        for (tint, ink, _) in badges {
                            check("badge", ink, bg.blend(tint), 4.5);
                        }
                    }
                    if surface == "bar" {
                        let highlight = matched.background_color.expect("matched text");
                        for ink in [theme.text, theme.muted, states.on_ink] {
                            check(
                                "match",
                                matched.color.unwrap_or(ink),
                                bg.blend(highlight),
                                4.5,
                            );
                        }
                        check("drag grip", theme.dimmed.opacity(0.8), bg, 3.);
                    }
                    // A nested action's translucent fill lies on the parent state.
                    // Its text lifts on interaction. The tab close and row icons
                    // can retain their own ink, as can the keyboard focus ring.
                    for (action, tint) in fills(theme.row) {
                        let nested = bg.blend(tint);
                        check(action, theme.text, nested, 4.5);
                        check(action, theme.strong, nested, 4.5);
                        check(action, theme.muted, nested, 3.);
                        check(action, theme.dimmed, nested, 3.);
                        check(action, theme.primary, nested, 3.);
                        check(action, theme.row.on_ink, nested, 3.);
                        if surface == "bar" && state == "on" {
                            check("selection delete", theme.error, nested, 3.);
                        }
                        if contrast::active() || state == "rest" {
                            check(action, theme.row.on_ink, nested, 4.5);
                        }
                    }
                }
            }
        });
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[gpui::test]
    fn no_two_states_look_the_same(cx: &mut TestAppContext) {
        each_theme(cx, |theme, _, name| {
            for (states, surface) in [
                (theme.bar, theme.chrome),
                (theme.strip, theme.tab_bar),
                (theme.raised, theme.overlay),
                (theme.row, theme.chrome),
            ] {
                let mut seen = vec![("rest", over(surface, surface))];
                for (state, fill) in fills(states) {
                    let fill = over(fill, surface);
                    for (other, before) in &seen {
                        let apart: u32 = fill
                            .to_be_bytes()
                            .iter()
                            .zip(before.to_be_bytes())
                            .map(|(a, b)| u32::from(a.abs_diff(b)))
                            .sum();
                        // In a contrast theme the frame tells "on" from the grays.
                        assert!(apart >= 8, "{state} and {other}: {apart}, {name}");
                    }
                    seen.push((state, fill));
                }
                if contrast::active() {
                    assert!(states.frame.is_some());
                    continue;
                }
                // Gray is now, blue is on.
                let blue = |fill: Hsla| {
                    let [r, _, b, _] = over(fill, surface).to_be_bytes();
                    i32::from(b) - i32::from(r)
                };
                assert!(states.frame.is_none());
                assert!(
                    blue(states.hover) <= 0 && blue(states.pressed) <= 0,
                    "{name}"
                );
                assert!(blue(states.on) >= 2 && blue(states.on_hover) >= 2, "{name}");
                assert!(
                    blue(states.on) - blue(states.pressed) >= 5
                        && blue(states.on_hover) - blue(states.pressed) >= 5,
                    "{name}"
                );
            }
        });
    }

    struct Host {
        on: bool,
        open: bool,
        disabled: bool,
        focus: gpui::FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                IconButton::new("state", "ph:hand", "Hand")
                    .pressed(self.on)
                    .open(self.open)
                    .disabled(self.disabled)
                    .focus_handle(self.focus.clone()),
            )
        }
    }

    /// The states a person can bring a real button into, and the fill each one draws.
    #[gpui::test]
    fn a_button_draws_each_state_and_its_ring_over_all(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            on: false,
            open: false,
            disabled: false,
            focus: cx.focus_handle(),
        });
        let theme = Theme::new(cx.read(|cx| cx.global::<Settings>().active.dark));
        let bar = theme.bar;
        let away = gpui::point(px(400.), px(400.));
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window
                    .painted_quads()
                    .iter()
                    .map(|quad| quad.background)
                    .collect::<Vec<Background>>()
            })
        };
        let has = |found: &[Background], fill: Hsla| found.contains(&fill.into());
        draw(cx);
        let center = cx.debug_bounds("icon-button:state").unwrap().center();
        for (on, open, rest, pointed) in [
            (false, false, None, bar.hover),
            (false, true, Some(bar.pressed), bar.pressed),
            (true, false, Some(bar.on), bar.on_hover),
        ] {
            host.update(cx, |host, cx| {
                (host.on, host.open) = (on, open);
                cx.notify();
            });
            cx.simulate_mouse_move(away, None, Modifiers::none());
            let found = draw(cx);
            for (state, fill) in fills(bar) {
                let wanted = rest == Some(fill);
                assert_eq!(has(&found, fill), wanted, "{state} of {on} {open} at rest");
            }
            cx.simulate_mouse_move(center, None, Modifiers::none());
            assert!(has(&draw(cx), pointed), "{on} {open} under the pointer");
            cx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
            assert!(has(&draw(cx), bar.pressed), "{on} {open} pressed");
            cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
            // The keyboard's ring adds to the state and does not replace its fill.
            cx.simulate_mouse_move(away, None, Modifiers::none());
            cx.update(|window, cx| {
                let focus = host.read(cx).focus.clone();
                window.focus(&focus, cx);
            });
            cx.simulate_keystrokes("shift-f9");
            let found = draw(cx);
            for (state, fill) in fills(bar) {
                let wanted = rest == Some(fill);
                assert_eq!(
                    has(&found, fill),
                    wanted,
                    "{state} of {on} {open} with the ring"
                );
            }
            cx.update(|window, cx| window.blur(cx));
        }
        host.update(cx, |host, cx| {
            (host.on, host.open, host.disabled) = (false, false, true);
            cx.notify();
        });
        cx.simulate_mouse_move(center, None, Modifiers::none());
        let found = draw(cx);
        assert!(!has(&found, bar.hover), "a disabled button answers nothing");
    }
}
