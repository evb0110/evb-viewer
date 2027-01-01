//! The state colours on real parts of the app.
use super::{
    IconButton, StateColors,
    choice::{Badge, BadgeTone, BadgeVariant},
    contrast::{THEMES, ratio, set},
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    Background, Context, Hsla, IntoElement, Modifiers, MouseButton, ParentElement, Render, Rgba,
    Styled, TestAppContext, Window, div, px,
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

#[gpui::test]
fn a_badge_reads_on_every_raised_state_in_every_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        for colors in [None].into_iter().chain(THEMES.map(Some)) {
            set(colors, cx);
            for dark in [false, true] {
                let theme = Theme::new(dark);
                let badges = [
                    Badge::new("Default").colors(dark),
                    Badge::new("Default")
                        .variant(BadgeVariant::Soft)
                        .colors(dark),
                    Badge::new("Size").tone(BadgeTone::Neutral).colors(dark),
                ];
                for (state, fill) in [("rest", theme.overlay)]
                    .into_iter()
                    .chain(fills(theme.raised))
                {
                    let surface = theme.overlay.blend(fill);
                    for (tint, ink, _) in &badges {
                        let bg = surface.blend(*tint);
                        let found = ratio(over(*ink, bg), over(bg, theme.overlay));
                        assert!(
                            found >= 4.5,
                            "{state}: {found:.3}, dark: {dark}, {colors:x?}"
                        );
                    }
                }
            }
        }
        set(None, cx);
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
