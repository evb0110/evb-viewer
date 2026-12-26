//! The system's contrast theme (Windows: Settings, Accessibility, Contrast themes). While one is
//! on, its few colours replace both of the app's palettes, as `forced-colors` does in Stable.
//! [`palette`] is the one place that chooses a palette; pages keep their own colours.
use super::tokens::{DARK, LIGHT, Palette};
use gpui::{App, HighlightStyle, Hsla, rgba};
use std::cell::Cell;

/// The colours a contrast theme sets, as 0xRRGGBBAA.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemColors {
    pub window: u32,
    pub text: u32,
    /// Disabled text.
    pub gray: u32,
    pub highlight: u32,
    pub highlight_text: u32,
}

thread_local! {
    // Colours are read while GPUI's thread renders, often without an `App` at hand.
    static ACTIVE: Cell<Option<SystemColors>> = const { Cell::new(None) };
}

/// The palette to draw with: the contrast theme's, else the light or dark one.
pub fn palette(dark: bool) -> Palette {
    match ACTIVE.get() {
        Some(colors) => colors.palette(),
        None if dark => DARK,
        None => LIGHT,
    }
}

/// A translucent match can obscure the selected caption's accent ink.
pub fn search_match(palette: &Palette) -> HighlightStyle {
    let (ink, fill) = if active() {
        (Some(rgba(palette.primary_fg).into()), palette.primary)
    } else {
        (None, palette.search_highlight_bg)
    };
    HighlightStyle {
        color: ink,
        background_color: Some(rgba(fill).into()),
        ..Default::default()
    }
}

/// Whether the interface is drawn light on dark. A contrast theme decides over the setting.
pub fn is_dark(dark: bool) -> bool {
    ACTIVE.get().map_or(dark, |colors| colors.is_dark())
}

pub fn active() -> bool {
    ACTIVE.get().is_some()
}

/// The ink on a filled control: `color`, unless a contrast theme names its own.
pub fn on_fill(color: Hsla) -> Hsla {
    match ACTIVE.get() {
        Some(colors) => rgba(colors.palette().primary_fg).into(),
        None => color,
    }
}

/// Draw with the colours of a contrast theme, or with the app's own again.
pub fn set(colors: Option<SystemColors>, cx: &mut App) {
    if ACTIVE.replace(colors) != colors {
        // The library's own colours come back only when it loads its theme again.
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
    if cfg!(test) {
        return;
    }
    #[cfg(windows)]
    let colors = windows::colors();
    #[cfg(not(windows))]
    let colors = None;
    set(colors, cx);
}

fn channels(color: u32) -> [f32; 3] {
    let [r, g, b, _] = color.to_be_bytes();
    [r, g, b].map(f32::from)
}

pub(crate) fn luminance(color: u32) -> f32 {
    let [r, g, b] = channels(color).map(|channel| {
        let c = channel / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG's contrast ratio of two opaque colours.
pub(crate) fn ratio(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// `own` as the ink on `fill` when it is readable there, else black or white.
fn ink_on(fill: u32, own: u32) -> u32 {
    const BLACK: u32 = 0x000000ff;
    const WHITE: u32 = 0xffffffff;
    if ratio(own, fill) >= 4.5 {
        own
    } else if ratio(BLACK, fill) >= ratio(WHITE, fill) {
        BLACK
    } else {
        WHITE
    }
}

impl SystemColors {
    fn is_dark(self) -> bool {
        luminance(self.window) < luminance(self.text)
    }

    /// The window colour with a little of the text colour: a surface that stands out while the
    /// text on it stays readable.
    fn tint(self, amount: f32) -> u32 {
        let (from, to) = (channels(self.window), channels(self.text));
        let [r, g, b] =
            std::array::from_fn(|i| (from[i] + (to[i] - from[i]) * amount).round() as u8);
        u32::from_be_bytes([r, g, b, 0xff])
    }

    fn palette(self) -> Palette {
        let Self {
            window, text, gray, ..
        } = self;
        // What is on also gets a frame (`ui::state`).
        let (pointed, pressed, on, on_pointed) = (
            self.tint(0.08),
            self.tint(0.24),
            self.tint(0.12),
            self.tint(0.16),
        );
        // Inside a row that shows one of those itself.
        let (row_pointed, row_pressed) = (self.tint(0.2), self.tint(0.28));
        let (hover, selected, strong) = (self.tint(0.08), self.tint(0.12), self.tint(0.3));
        // A person may choose a highlight that only works as a fill. It is also an ink here,
        // including over every bar, strip and raised state fill.
        let (accent, on_accent) = if [window, pointed, pressed, on, on_pointed]
            .into_iter()
            .all(|surface| ratio(self.highlight, surface) >= 4.5)
        {
            (self.highlight, ink_on(self.highlight, self.highlight_text))
        } else {
            (text, ink_on(text, window))
        };
        Palette {
            bg: window,
            bg_elevated: window,
            surface_overlay: window,
            bg_muted: hover,
            bg_accented: strong,
            bg_inverted: text,
            text,
            text_toned: text,
            text_muted: text,
            text_dimmed: text,
            text_highlighted: text,
            // Also the ink on a status colour, which is the text colour here.
            text_inverted: ink_on(text, window),
            border: text,
            border_accented: text,
            border_inverted: text,
            warning: text,
            error: text,
            info: text,
            success: text,
            progress_track: strong,
            progress_indicator: accent,
            progress_edge_accent: accent,
            field_border: text,
            choice_selected_bg: selected,
            choice_selected_border: accent,
            accent_soft_bg: strong,
            primary: accent,
            primary_hover: accent,
            primary_fg: on_accent,
            window_bg: window,
            chrome: window,
            chrome_hover: hover,
            chrome_subtle_hover: hover,
            tabbar_bg: window,
            toolbar_bg: window,
            toolbar_border: text,
            toolbar_separator: text,
            toolbar_control_hover_bg: hover,
            toolbar_control_active_bg: selected,
            toolbar_control_active_hover_bg: selected,
            control_active_bg: selected,
            control_active_hover_bg: selected,
            state_bar_hover: pointed,
            state_bar_pressed: pressed,
            state_bar_on: on,
            state_bar_on_hover: on_pointed,
            state_strip_hover: pointed,
            state_strip_pressed: pressed,
            state_strip_on: on,
            state_strip_on_hover: on_pointed,
            state_raised_hover: pointed,
            state_raised_pressed: pressed,
            state_raised_on: on,
            state_raised_on_hover: on_pointed,
            state_row_hover: row_pointed,
            state_row_pressed: row_pressed,
            state_row_on: on,
            state_row_on_hover: on_pointed,
            sidebar_bg: window,
            sidebar_border: text,
            sidebar_control_hover_bg: hover,
            toolbar_control_inactive_fg: text,
            toolbar_control_hover_fg: text,
            toolbar_control_disabled_fg: gray,
            toolbar_focus_ring: accent,
            toolbar_menu_trigger_fg: text,
            toolbar_menu_popover_bg: window,
            nav_bg_hover: hover,
            nav_bg_active: selected,
            nav_bg_active_hover: selected,
            editor_pane_grid_bg: window,
            status_bar_bg: window,
            status_bar_divider: text,
            status_folder_hover_bg: hover,
            document_viewer_bg: window,
            document_thumbnails_background: window,
            pdf_viewer_bg: window,
            start_bg: window,
            start_card_bg: window,
            start_card_border: text,
            start_row_divider: text,
            start_row_hover_bg: hover,
            assistant_user_bg: selected,
            pdf_color_swatch_border: text,
            document_search_result_focus_ring: accent,
            pdf_context_menu_divider: text,
            pdf_context_menu_item_fg: text,
            pdf_context_menu_swatch_border: text,
            pdf_context_menu_panel_action_border: text,
            scrollbar_thumb: text,
            scrollbar_thumb_hover: accent,
            ..if self.is_dark() { DARK } else { LIGHT }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::SystemColors;
    use windows_sys::Win32::{
        Graphics::Gdi::{
            COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
            GetSysColor,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
        },
    };

    /// The colours of the contrast theme, if one is on.
    pub(super) fn colors() -> Option<SystemColors> {
        let size = size_of::<HIGHCONTRASTW>() as u32;
        let mut contrast = HIGHCONTRASTW {
            cbSize: size,
            ..Default::default()
        };
        // SAFETY: the query writes one HIGHCONTRASTW of the size given.
        let read = unsafe {
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, size, (&raw mut contrast).cast(), 0)
        };
        if read == 0 || contrast.dwFlags & HCF_HIGHCONTRASTON == 0 {
            return None;
        }
        // GetSysColor answers 0x00BBGGRR.
        let color = |index| {
            // SAFETY: reads one system colour.
            let [r, g, b, _] = unsafe { GetSysColor(index) }.to_le_bytes();
            u32::from_be_bytes([r, g, b, 0xff])
        };
        Some(SystemColors {
            window: color(COLOR_WINDOW),
            text: color(COLOR_WINDOWTEXT),
            gray: color(COLOR_GRAYTEXT),
            highlight: color(COLOR_HIGHLIGHT),
            highlight_text: color(COLOR_HIGHLIGHTTEXT),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::shell::{settings::Settings, theme::Theme};
    use gpui::{Rgba, TestAppContext};

    const fn theme(
        window: u32,
        text: u32,
        gray: u32,
        highlight: u32,
        highlight_text: u32,
    ) -> SystemColors {
        SystemColors {
            window,
            text,
            gray,
            highlight,
            highlight_text,
        }
    }

    pub(crate) const AQUATIC: SystemColors =
        theme(0x202020ff, 0xffffffff, 0xa6a6a6ff, 0x8ee3f0ff, 0x263b50ff);
    /// The themes Windows 11 comes with, one whose highlight is no ink, two with a grey one,
    /// and a light theme whose highlight clears `pressed` (0.24) but fails `row_pressed` (0.28).
    pub(crate) const THEMES: [SystemColors; 8] = [
        AQUATIC,
        theme(0xfffaefff, 0x3d3d3dff, 0x676767ff, 0x903909ff, 0xfff5e3ff),
        theme(0x2d3236ff, 0xffffffff, 0xa6a6a6ff, 0xa1bfdeff, 0x212d3bff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xd6b4fdff, 0x2b2b2bff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0x000080ff, 0xffffffff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xa0a0a0ff, 0xffffffff),
        theme(0xffffffff, 0x000000ff, 0x595959ff, 0x606060ff, 0x000000ff),
        theme(0xffffffff, 0x000000ff, 0x595959ff, 0x505050ff, 0xffffffff),
    ];

    fn hex(color: Hsla) -> u32 {
        let color = Rgba::from(color);
        let byte = |c: f32| (c * 255.).round() as u8;
        u32::from_be_bytes([byte(color.r), byte(color.g), byte(color.b), byte(color.a)])
    }

    #[gpui::test]
    fn matched_selected_annotation_caption_stays_readable(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            for colors in THEMES {
                set(Some(colors), cx);
                let bar = Theme::new(false).bar;
                let style = search_match(&palette(false));
                let ink = style.color.unwrap_or(bar.on_ink);
                let highlight = style.background_color.expect("matched caption");
                for (state, fill) in [
                    ("rest", bar.on),
                    ("hover", bar.on_hover),
                    ("pressed", bar.pressed),
                ] {
                    let found = ratio(hex(ink), hex(fill.blend(highlight)));
                    assert!(found >= 4.5, "{state}: {found}, {colors:x?}");
                }
            }
            set(None, cx);
        });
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
                        for (kind, fg) in [("button", note.button_fg), ("delete", note.delete_fg)] {
                            let c = ratio(hex(fg), hex(fill));
                            assert!(
                                c >= 4.5,
                                "{kind} {state} contrast {c:.2} < 4.5 in {colors:x?}"
                            );
                        }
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

    #[test]
    fn every_ink_reads_on_every_surface_of_a_contrast_theme() {
        for colors in THEMES {
            let p = colors.palette();
            for surface in [
                p.bg,
                p.chrome_hover,
                p.toolbar_control_active_bg,
                p.bg_accented,
                p.state_bar_hover,
                p.state_bar_pressed,
                p.state_bar_on,
                p.state_bar_on_hover,
                p.state_row_hover,
                p.state_row_pressed,
            ] {
                assert!(ratio(p.text, surface) >= 4.5, "text of {colors:x?}");
            }
            for surface in [
                p.bg,
                p.chrome_hover,
                p.toolbar_control_active_bg,
                p.state_bar_hover,
                p.state_bar_pressed,
                p.state_bar_on,
                p.state_bar_on_hover,
            ] {
                assert!(ratio(p.primary, surface) >= 4.5, "accent of {colors:x?}");
            }
            // Filled controls: the main button, and one filled with a status colour.
            for (fill, ink) in [(p.primary, p.primary_fg), (p.error, p.text_inverted)] {
                assert!(ratio(ink, fill) >= 4.5, "fill of {colors:x?}");
            }
            assert!(ratio(p.toolbar_control_disabled_fg, p.bg) >= 4.5);
        }
    }

    #[gpui::test]
    fn the_icon_on_the_error_colour_reads_in_every_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for colors in [None].into_iter().chain(THEMES.map(Some)) {
                set(colors, cx);
                for dark in [false, true] {
                    let theme = Theme::new(dark);
                    let ratio = ratio(hex(theme.on_error), hex(theme.error));
                    assert!(ratio >= 4.5, "{ratio}, dark: {dark}, {colors:x?}");
                }
            }
            set(None, cx);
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
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("ui/contrast.rs")
                {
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
