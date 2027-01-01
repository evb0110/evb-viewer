//! The system's contrast theme (Windows: Settings, Accessibility, Contrast themes), or
//! [`increased`] with Increase Contrast on a Mac. While one is on, its few colours replace both of the app's palettes, as `forced-colors` does in Stable.
//! [`palette`] is the one place that chooses a palette; pages keep their own colours.
use super::tokens::{DARK, LIGHT, Palette};
use gpui::{HighlightStyle, Hsla, Rgba, rgba};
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
pub fn search_match(dark: bool) -> HighlightStyle {
    let palette = palette(dark);
    let (ink, fill) = if active() || dark {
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

/// Draw with the colours of a contrast theme, or with the app's own again. Whether that changes
/// anything: then draw the windows again.
pub fn set(colors: Option<SystemColors>) -> bool {
    ACTIVE.replace(colors) != colors
}

/// The colours of the system's contrast theme, while one is on. A Mac only says that it wants more
/// contrast, so there `dark`, the app's own setting, still chooses between light and dark.
pub fn system(dark: bool) -> Option<SystemColors> {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .accessibilityDisplayShouldIncreaseContrast()
            .then(|| increased(dark))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dark;
        #[cfg(windows)]
        return windows::colors();
        #[cfg(not(windows))]
        None
    }
}

/// The colours for a system that asks for more contrast and names none.
pub const fn increased(dark: bool) -> SystemColors {
    if dark {
        theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0x8ec5ffff, 0x000000ff)
    } else {
        theme(0xffffffff, 0x000000ff, 0x595959ff, 0x003e99ff, 0xffffffff)
    }
}

fn channels(color: u32) -> [f32; 3] {
    let [r, g, b, _] = color.to_be_bytes();
    [r, g, b].map(f32::from)
}

pub fn luminance(color: u32) -> f32 {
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
pub fn ratio(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// `top` as it shows over the opaque `under`.
pub fn over(top: Hsla, under: Hsla) -> u32 {
    let (top, under) = (Rgba::from(top), Rgba::from(under));
    let mix = |t: f32, u: f32| ((t * top.a + u * (1. - top.a)) * 255.).round() as u8;
    u32::from_be_bytes([
        mix(top.r, under.r),
        mix(top.g, under.g),
        mix(top.b, under.b),
        0xff,
    ])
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
    pub fn is_dark(self) -> bool {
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
            warning_ink: text,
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
    pub fn colors() -> Option<SystemColors> {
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

pub const AQUATIC: SystemColors = theme(0x202020ff, 0xffffffff, 0xa6a6a6ff, 0x8ee3f0ff, 0x263b50ff);
/// The themes Windows 11 comes with, one whose highlight is no ink, two with a grey one,
/// a light theme whose highlight clears `pressed` (0.24) but fails `row_pressed` (0.28), and what a
/// Mac with Increase Contrast gets.
pub const THEMES: [SystemColors; 10] = [
    AQUATIC,
    theme(0xfffaefff, 0x3d3d3dff, 0x676767ff, 0x903909ff, 0xfff5e3ff),
    theme(0x2d3236ff, 0xffffffff, 0xa6a6a6ff, 0xa1bfdeff, 0x212d3bff),
    theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xd6b4fdff, 0x2b2b2bff),
    theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0x000080ff, 0xffffffff),
    theme(0x000000ff, 0xffffffff, 0xa6a6a6ff, 0xa0a0a0ff, 0xffffffff),
    theme(0xffffffff, 0x000000ff, 0x595959ff, 0x606060ff, 0x000000ff),
    theme(0xffffffff, 0x000000ff, 0x595959ff, 0x505050ff, 0xffffffff),
    increased(false),
    increased(true),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn hex(color: Hsla) -> u32 {
        let color = Rgba::from(color);
        let byte = |c: f32| (c * 255.).round() as u8;
        u32::from_be_bytes([byte(color.r), byte(color.g), byte(color.b), byte(color.a)])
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

    #[test]
    fn more_contrast_keeps_the_choice_of_light_or_dark_and_a_blue_accent() {
        for dark in [false, true] {
            let colors = increased(dark);
            assert_eq!(colors.is_dark(), dark);
            assert_eq!(colors.palette().primary, colors.highlight);
        }
    }

    #[test]
    fn the_icon_on_the_error_colour_reads_in_every_palette() {
        {
            for colors in [None].into_iter().chain(THEMES.map(Some)) {
                set(colors);
                for dark in [false, true] {
                    let theme = Theme::new(dark);
                    let ratio = ratio(hex(theme.on_error), hex(theme.error));
                    assert!(ratio >= 4.5, "{ratio}, dark: {dark}, {colors:x?}");
                }
            }
            set(None);
        }
    }
}
