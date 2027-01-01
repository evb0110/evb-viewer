//! The state colours on real parts of the app.
use super::{
    IconButton, Press, StateColors,
    choice::{Badge, BadgeTone, BadgeVariant},
    contrast::{THEMES, over, ratio, set},
};
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    App, Background, Context, Hsla, IntoElement, Modifiers, MouseButton, ParentElement, Render,
    Rgba, Styled, TestAppContext, Window, div, px,
};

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
                .press(Press::when(!self.disabled, |_, _, _| {}))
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

fn hex(color: Hsla) -> u32 {
    let color = Rgba::from(color);
    let byte = |c: f32| (c * 255.).round() as u8;
    u32::from_be_bytes([byte(color.r), byte(color.g), byte(color.b), byte(color.a)])
}

#[gpui::test]
fn a_contrast_theme_replaces_both_palettes_and_leaves_again(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        super::install(cx);
        let own = [false, true].map(Theme::new);
        let danger = |cx: &App| {
            let library = gpui_component::Theme::global(cx);
            [
                library.danger,
                library.danger_foreground,
                library.button_danger_foreground,
            ]
            .map(hex)
        };
        let own_danger = danger(cx);
        for colors in THEMES {
            set(Some(colors), cx);
            for dark in [false, true] {
                let theme = Theme::new(dark);
                assert_eq!(hex(theme.chrome), colors.window);
                assert_eq!(hex(theme.text), colors.text);
                assert_eq!(hex(theme.border), colors.text);
                assert_eq!(hex(theme.page), 0xffffffff, "a page keeps its paper");
                let note = Theme::note(dark, Some([0xf5, 0x9e, 0x0b]));
                let blue_note = Theme::note(dark, Some([0x25, 0x63, 0xeb]));
                assert_eq!(
                    note, blue_note,
                    "contrast themes keep system note colours regardless of accent"
                );
                assert_eq!(
                    (
                        hex(note.bg),
                        hex(note.title_bg),
                        hex(note.border),
                        hex(note.pin_bg),
                        hex(note.text),
                        hex(note.pin_fg),
                    ),
                    (
                        colors.window,
                        colors.window,
                        colors.text,
                        colors.window,
                        colors.text,
                        colors.text,
                    )
                );
                assert!(ratio(hex(note.text), hex(note.bg)) >= 4.5);
                assert!(ratio(hex(note.pin_fg), hex(note.pin_selected_bg)) >= 4.5);
                // Header button hover/pressed states stay >= 4.5 in every contrast theme.
                for (state, fill) in [
                    ("hover", note.button_states.hover),
                    ("pressed", note.button_states.pressed),
                ] {
                    let c = ratio(hex(note.button_fg), hex(fill));
                    assert!(
                        c >= 4.5,
                        "button {state} contrast {c:.2} < 4.5 in {colors:x?}"
                    );
                }
                // Pin edges, dashed connectors, and card outer edge stay >= 3.0 on white/cream paper.
                let blend = |fg: Hsla, bg: u32| {
                    let fg = Rgba::from(fg);
                    let a = fg.a.clamp(0.0, 1.0);
                    let [br, bg_c, bb, _] = bg.to_be_bytes();
                    let mix = |f: f32, b: u8| {
                        ((f * a + (b as f32 / 255.0) * (1.0 - a)).clamp(0.0, 1.0) * 255.0).round()
                            as u8
                    };
                    u32::from_be_bytes([mix(fg.r, br), mix(fg.g, bg_c), mix(fg.b, bb), 0xff])
                };
                let card_paper_edge = note.card_outer_border.unwrap_or(note.border);
                for (paper_name, paper) in [
                    ("white", 0xffffffff),
                    ("cream", 0xf4ecd8ff),
                    ("aged-cream", 0xefe6d0ff),
                ] {
                    for (edge_name, edge) in [
                        ("pin_border", note.pin_border),
                        (
                            "pin_selected_border",
                            note.pin_selected_border.opacity(0.92),
                        ),
                        ("card_paper_edge", card_paper_edge),
                    ] {
                        let c = ratio(blend(edge, paper), paper);
                        assert!(
                            c >= 3.0,
                            "{edge_name} on {paper_name} contrast {c:.2} < 3.0 in {colors:x?}"
                        );
                    }
                }
            }
            let library = gpui_component::Theme::global(cx);
            assert_eq!(hex(library.background), colors.window);
            assert_eq!(library.mode.is_dark(), colors.is_dark());
            let [fill, inks @ ..] = danger(cx);
            for ink in inks {
                assert!(ratio(ink, fill) >= 4.5, "danger of {colors:x?}");
            }
        }
        set(None, cx);
        assert_eq!([false, true].map(Theme::new), own);
        assert!(!gpui_component::Theme::global(cx).mode.is_dark());
        assert_eq!(danger(cx), own_danger);
        // Also when the contrast theme was as light as the app.
        set(Some(THEMES[1]), cx);
        assert!(!gpui_component::Theme::global(cx).mode.is_dark());
        set(None, cx);
        assert_eq!(danger(cx), own_danger);
    });
}

/// A light or dark palette named directly would ignore the contrast theme.
#[test]
fn only_this_module_chooses_a_palette() {
    fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                let code = source.split("#[cfg(test)]\nmod tests").next().unwrap();
                found.extend(
                    code.lines()
                        .filter(|line| line.contains(concat!("tokens::", "DARK")))
                        .filter(|line| !line.trim_start().starts_with("//"))
                        .map(|line| format!("{}: {}", path.display(), line.trim())),
                );
            }
        }
    }
    let mut found = Vec::new();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(
        found.is_empty(),
        "use ui::contrast::palette:\n{}",
        found.join("\n")
    );
}
