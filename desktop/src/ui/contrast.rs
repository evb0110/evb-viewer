//! System contrast settings:
//! - Windows Contrast themes (Settings -> Accessibility -> Contrast themes): their colours
//!   replace both app palettes, as `forced-colors` does in Stable.
//! - macOS Increase Contrast and Linux `org.freedesktop.appearance` `contrast`: strengthen borders,
//!   text, status colours and focus rings while keeping the chosen light or dark mode.
//!
//! [`palette`] is the one place that chooses a palette; pages keep their own colours.
use super::tokens::{DARK, LIGHT, Palette};
use gpui::{App, Hsla, rgba};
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
    // macOS Increase Contrast / Linux portal high contrast.
    static INCREASED: Cell<bool> = const { Cell::new(false) };
}

/// The palette to draw with: a Windows contrast theme's, else high-contrast light/dark when the OS
/// requests increased contrast, else the standard light or dark palette.
pub fn palette(dark: bool) -> Palette {
    match ACTIVE.get() {
        Some(colors) => colors.palette(),
        None if INCREASED.get() => increased_palette(dark),
        None if dark => DARK,
        None => LIGHT,
    }
}

/// Whether the interface is drawn light on dark. A contrast theme decides over the setting.
pub fn is_dark(dark: bool) -> bool {
    ACTIVE.get().map_or(dark, |colors| colors.is_dark())
}

pub fn active() -> bool {
    ACTIVE.get().is_some()
}

/// Whether the OS asks for increased contrast (macOS Increase Contrast or Linux portal contrast).
#[cfg(test)]
pub fn increased() -> bool {
    INCREASED.get()
}

/// The ink on a filled control: `color`, unless a contrast theme names its own.
pub fn on_fill(color: Hsla) -> Hsla {
    match ACTIVE.get() {
        Some(colors) => rgba(colors.palette().primary_fg).into(),
        None => color,
    }
}

fn sync_theme(cx: &mut App) {
    // The library's own colours come back only when it loads its theme again.
    if cx.has_global::<gpui_component::Theme>() {
        let mode = gpui_component::Theme::global(cx).mode;
        gpui_component::Theme::change(mode, None, cx);
    }
    super::sync(cx);
    cx.refresh_windows();
}

/// Draw with the colours of a contrast theme, or with the app's own again.
pub fn set(colors: Option<SystemColors>, cx: &mut App) {
    if ACTIVE.replace(colors) != colors {
        sync_theme(cx);
    }
}

/// Toggle increased-contrast palettes (macOS Increase Contrast, Linux portal contrast).
pub fn set_increased(increased: bool, cx: &mut App) {
    if INCREASED.replace(increased) != increased {
        sync_theme(cx);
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
    {
        set(windows::colors(), cx);
        set_increased(false, cx);
    }
    #[cfg(not(windows))]
    set(None, cx);
    #[cfg(target_os = "macos")]
    set_increased(
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast(),
        cx,
    );
    #[cfg(target_os = "linux")]
    cx.spawn(async move |cx| {
        if let Some(high) = linux::high_contrast().await {
            cx.update(|cx| set_increased(high, cx));
        }
    })
    .detach();
}

fn channels(color: u32) -> [f32; 3] {
    let [r, g, b, _] = color.to_be_bytes();
    [r, g, b].map(f32::from)
}

fn luminance(color: u32) -> f32 {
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
fn ratio(a: u32, b: u32) -> f32 {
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
        let (hover, selected, strong) = (self.tint(0.08), self.tint(0.12), self.tint(0.3));
        // A person may choose a highlight that only works as a fill. It is also an ink here.
        let (accent, on_accent) = if ratio(self.highlight, selected) >= 4.5 {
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

/// Stronger light and dark palettes when the OS asks for increased contrast
/// (`prefers-contrast: more` / macOS Increase Contrast / Linux appearance contrast).
fn increased_palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: 0x0c0d0cff,
            bg_elevated: 0x1a1b19ff,
            surface_overlay: 0x1a1b19ff,
            bg_muted: 0x1a1b19ff,
            bg_accented: 0x2c2e2bff,
            bg_inverted: 0xffffffff,
            text: 0xffffffff,
            text_toned: 0xebebeaff,
            text_muted: 0xdcdcd8ff,
            text_dimmed: 0xc8c8c4ff,
            text_highlighted: 0xffffffff,
            text_inverted: 0x0c0d0cff,
            border: 0x9e9e98ff,
            border_accented: 0xd0d0caff,
            border_inverted: 0xffffffff,
            warning: 0xffdc5cff,
            error: 0xff8a8dff,
            info: 0x8cc2ffff,
            success: 0x7ce68eff,
            progress_track: 0x4a4a46ff,
            progress_indicator: 0xd4e8ffff,
            progress_edge_accent: 0xd4e8ffff,
            field_border: 0xd0d0caff,
            choice_selected_bg: 0x2a3540ff,
            choice_selected_border: 0xd4e8ffff,
            accent_soft_bg: 0x2a3540ff,
            primary: 0xd4e8ffff,
            primary_hover: 0xeaf4ffff,
            primary_fg: 0x0c0d0cff,
            window_bg: 0x0c0d0cff,
            chrome: 0x0c0d0cff,
            chrome_hover: 0x252724ff,
            chrome_subtle_hover: 0x252724ff,
            tabbar_bg: 0x000000ff,
            toolbar_bg: 0x0c0d0cff,
            toolbar_border: 0x9e9e98ff,
            toolbar_separator: 0x9e9e98ff,
            toolbar_control_hover_bg: 0x252724ff,
            toolbar_control_active_bg: 0x2a3540ff,
            toolbar_control_active_hover_bg: 0x354352ff,
            control_active_bg: 0x2a3540ff,
            control_active_hover_bg: 0x354352ff,
            sidebar_bg: 0x0c0d0cff,
            sidebar_border: 0x9e9e98ff,
            sidebar_control_hover_bg: 0x252724ff,
            toolbar_control_inactive_fg: 0xffffffff,
            toolbar_control_hover_fg: 0xffffffff,
            toolbar_control_disabled_fg: 0xb5b5afff,
            toolbar_focus_ring: 0xd4e8ffff,
            toolbar_menu_trigger_fg: 0xffffffff,
            toolbar_menu_popover_bg: 0x1a1b19ff,
            nav_bg_hover: 0x252724ff,
            nav_bg_active: 0x2a3540ff,
            nav_bg_active_hover: 0x354352ff,
            status_bar_bg: 0x0c0d0cff,
            status_bar_divider: 0x9e9e98ff,
            status_folder_hover_bg: 0x252724ff,
            start_card_bg: 0x0c0d0cff,
            start_card_border: 0x9e9e98ff,
            start_row_divider: 0x9e9e98ff,
            start_row_hover_bg: 0x252724ff,
            assistant_user_bg: 0x2a3540ff,
            pdf_color_swatch_border: 0x9e9e98ff,
            document_search_result_focus_ring: 0xd4e8ffff,
            pdf_context_menu_divider: 0x9e9e98ff,
            pdf_context_menu_item_fg: 0xffffffff,
            pdf_context_menu_swatch_border: 0x9e9e98ff,
            pdf_context_menu_panel_action_border: 0x9e9e98ff,
            scrollbar_thumb: 0xaeaea8ff,
            scrollbar_thumb_hover: 0xd4e8ffff,
            ..DARK
        }
    } else {
        Palette {
            bg: 0xffffffff,
            bg_elevated: 0xf7f7f5ff,
            surface_overlay: 0xffffffff,
            bg_muted: 0xeeeeecff,
            bg_accented: 0xdcdcd8ff,
            bg_inverted: 0x000000ff,
            text: 0x000000ff,
            text_toned: 0x1c1c1aff,
            text_muted: 0x262624ff,
            text_dimmed: 0x3b3b38ff,
            text_highlighted: 0x000000ff,
            text_inverted: 0xffffffff,
            border: 0x545450ff,
            border_accented: 0x262624ff,
            border_inverted: 0x000000ff,
            warning: 0x7a4200ff,
            error: 0xa80008ff,
            info: 0x0044b5ff,
            success: 0x00521bff,
            progress_track: 0xc8c8c4ff,
            progress_indicator: 0x16324fff,
            progress_edge_accent: 0x16324fff,
            field_border: 0x262624ff,
            choice_selected_bg: 0xd4dde6ff,
            choice_selected_border: 0x16324fff,
            accent_soft_bg: 0xd4dde6ff,
            primary: 0x16324fff,
            primary_hover: 0x0d2136ff,
            primary_fg: 0xffffffff,
            window_bg: 0xffffffff,
            chrome: 0xffffffff,
            chrome_hover: 0xe0e0dcff,
            chrome_subtle_hover: 0xe0e0dcff,
            tabbar_bg: 0xe6e6e2ff,
            toolbar_bg: 0xffffffff,
            toolbar_border: 0x545450ff,
            toolbar_separator: 0x545450ff,
            toolbar_control_hover_bg: 0xe0e0dcff,
            toolbar_control_active_bg: 0xd4dde6ff,
            toolbar_control_active_hover_bg: 0xc2d0deff,
            control_active_bg: 0xd4dde6ff,
            control_active_hover_bg: 0xc2d0deff,
            sidebar_bg: 0xffffffff,
            sidebar_border: 0x545450ff,
            sidebar_control_hover_bg: 0xe0e0dcff,
            toolbar_control_inactive_fg: 0x000000ff,
            toolbar_control_hover_fg: 0x000000ff,
            toolbar_control_disabled_fg: 0x4a4a46ff,
            toolbar_focus_ring: 0x16324fff,
            toolbar_menu_trigger_fg: 0x000000ff,
            toolbar_menu_popover_bg: 0xffffffff,
            nav_bg_hover: 0xe0e0dcff,
            nav_bg_active: 0xd4dde6ff,
            nav_bg_active_hover: 0xc2d0deff,
            status_bar_bg: 0xffffffff,
            status_bar_divider: 0x545450ff,
            status_folder_hover_bg: 0xe0e0dcff,
            start_card_bg: 0xffffffff,
            start_card_border: 0x545450ff,
            start_row_divider: 0x545450ff,
            start_row_hover_bg: 0xe0e0dcff,
            assistant_user_bg: 0xd4dde6ff,
            pdf_color_swatch_border: 0x545450ff,
            document_search_result_focus_ring: 0x16324fff,
            pdf_context_menu_divider: 0x545450ff,
            pdf_context_menu_item_fg: 0x000000ff,
            pdf_context_menu_swatch_border: 0x545450ff,
            pdf_context_menu_panel_action_border: 0x545450ff,
            scrollbar_thumb: 0x545450ff,
            scrollbar_thumb_hover: 0x16324fff,
            ..LIGHT
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use zbus::{
        Connection, Proxy,
        zvariant::{OwnedValue, Value},
    };

    /// Reads XDG Desktop Portal `org.freedesktop.appearance` `contrast`
    /// (`0` = no preference, `1` = higher contrast).
    pub async fn high_contrast() -> Option<bool> {
        let connection = Connection::session().await.ok()?;
        let portal = Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .await
        .ok()?;
        let value = portal
            .call::<_, _, OwnedValue>("Read", &("org.freedesktop.appearance", "contrast"))
            .await
            .ok()?;
        match inner(&value) {
            Value::U32(contrast) => Some(*contrast == 1),
            _ => None,
        }
    }

    fn inner<'a>(mut value: &'a Value<'a>) -> &'a Value<'a> {
        while let Value::Value(next) = value {
            value = next;
        }
        value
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
    /// The themes Windows 11 comes with, one whose highlight is no ink, and two with a grey one.
    const THEMES: [SystemColors; 7] = [
        AQUATIC,
        theme(0xfffaefff, 0x3d3d3dff, 0x676767ff, 0x903909ff, 0xfff5e3ff),
        theme(0x2d3236ff, 0xffffffff, 0xa6a6a6ff, 0xa1bfdeff, 0x212d3bff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xd6b4fdff, 0x2b2b2bff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0x000080ff, 0xffffffff),
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xa0a0a0ff, 0xffffffff),
        theme(0xffffffff, 0x000000ff, 0x595959ff, 0x606060ff, 0x000000ff),
    ];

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
                    assert_eq!((hex(note.bg), hex(note.text)), (colors.window, colors.text));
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
            ] {
                assert!(ratio(p.text, surface) >= 4.5, "text of {colors:x?}");
            }
            for surface in [p.bg, p.chrome_hover, p.toolbar_control_active_bg] {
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

    #[gpui::test]
    fn increased_contrast_strengthens_both_palettes_and_yields_to_contrast_themes(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            set(None, cx);
            set_increased(true, cx);
            assert!(increased());
            for dark in [false, true] {
                let p = palette(dark);
                assert_eq!(is_dark(dark), dark);
                for surface in [p.bg, p.bg_elevated, p.bg_muted] {
                    for ink in [
                        p.text,
                        p.text_toned,
                        p.text_muted,
                        p.text_dimmed,
                        p.primary,
                        p.error,
                        p.warning,
                        p.info,
                        p.success,
                    ] {
                        assert!(
                            ratio(ink, surface) >= 6.5,
                            "increased contrast ink {ink:#x} on {surface:#x} (dark={dark})"
                        );
                    }
                    assert!(
                        ratio(p.border, surface) >= 6.0,
                        "increased border on {surface:#x} (dark={dark})"
                    );
                    assert!(
                        ratio(p.field_border, surface) >= 7.0,
                        "increased field_border on {surface:#x} (dark={dark})"
                    );
                }
                let theme = Theme::new(dark);
                assert!(ratio(hex(theme.on_error), hex(theme.error)) >= 4.5);
                assert!(ratio(p.primary_fg, p.primary) >= 7.0);
                assert_eq!(hex(theme.page), 0xffffffff, "a page keeps its paper");
            }
            // A Windows contrast theme still takes precedence over increased contrast.
            set(Some(AQUATIC), cx);
            assert_eq!(hex(Theme::new(false).chrome), AQUATIC.window);
            set(None, cx);
            set_increased(false, cx);
            assert!(!increased());
        });
    }

    #[test]
    fn default_palettes_meet_wcag_aa_contrast() {
        for (mode, p) in [("light", LIGHT), ("dark", DARK)] {
            for surface in [p.bg, p.bg_elevated, p.bg_muted] {
                for (name, ink) in [
                    ("text", p.text),
                    ("text_toned", p.text_toned),
                    ("text_muted", p.text_muted),
                    ("text_dimmed", p.text_dimmed),
                    ("primary", p.primary),
                    ("error", p.error),
                    ("warning", p.warning),
                    ("info", p.info),
                    ("success", p.success),
                ] {
                    let r = ratio(ink, surface);
                    assert!(
                        r >= 4.5,
                        "{mode} {name} ({ink:#x}) on {surface:#x}: ratio {r:.2} < 4.5"
                    );
                }
                for (name, border) in [
                    ("border_accented", p.border_accented),
                    ("field_border", p.field_border),
                ] {
                    let r = ratio(border, surface);
                    assert!(
                        r >= 3.0,
                        "{mode} {name} ({border:#x}) on {surface:#x}: ratio {r:.2} < 3.0"
                    );
                }
            }
            assert!(ratio(p.primary_fg, p.primary) >= 4.5, "{mode} primary_fg");
            assert!(ratio(p.text_inverted, p.error) >= 4.5, "{mode} on_error");
        }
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
