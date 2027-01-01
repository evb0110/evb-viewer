//! [`evb_ui::contrast`] for an app that also has the component library, whose own colours come
//! back only when it loads its theme again.
pub use evb_ui::contrast::*;
use gpui::App;

/// Draw with the colours of a contrast theme, or with the app's own again.
pub fn set(colors: Option<SystemColors>, cx: &mut App) {
    if evb_ui::contrast::set(colors) {
        if cx.has_global::<gpui_component::Theme>() {
            let mode = gpui_component::Theme::global(cx).mode;
            gpui_component::Theme::change(mode, None, cx);
        }
        super::sync(cx);
        cx.refresh_windows();
    }
}

/// Follows the system. Call it at start, when the system reports new colours and when a window
/// comes to the front.
pub fn follow_system(cx: &mut App) {
    // Tests decide for themselves, on any machine.
    if !cfg!(test) {
        set(system(), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{settings::Settings, theme::Theme};
    use gpui::{Hsla, Rgba, TestAppContext};

    fn hex(color: Hsla) -> u32 {
        let color = Rgba::from(color);
        let byte = |c: f32| (c * 255.).round() as u8;
        u32::from_be_bytes([byte(color.r), byte(color.g), byte(color.b), byte(color.a)])
    }

    #[gpui::test]
    fn a_contrast_theme_replaces_both_palettes_and_leaves_again(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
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
                            ((f * a + (b as f32 / 255.0) * (1.0 - a)).clamp(0.0, 1.0) * 255.0)
                                .round() as u8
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
}
