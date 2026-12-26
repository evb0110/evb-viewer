//! Semantic Folio tokens from app/assets/css/main.css. These apply to the
//! workspace and its controls, never to the document or annotation colors.
use crate::ui::state::StateColors;
use gpui::{BoxShadow, Hsla, StatefulInteractiveElement, Styled, px, rgba};

/// A button or tab with GPUI's standard Enter/Space activation. The ring
/// leaves the control's size, its neighbours' hit targets and the look of its
/// state (`ui::state`) unchanged.
pub trait KeyboardControl: StatefulInteractiveElement {
    /// Leave the sample colour and its selected border visible.
    fn keyboard_swatch(self, theme: Theme) -> Self {
        self.focusable()
            .tab_stop(true)
            .focus_visible(move |style| style.shadow(crate::ui::swatch::focus_ring(theme)))
    }

    fn keyboard_control(self, theme: Theme) -> Self {
        self.focusable().tab_stop(true).focus_visible(move |style| {
            style.shadow(vec![
                BoxShadow::new(px(0.), px(0.), theme.primary)
                    .spread_radius(px(2.))
                    .inset(),
            ])
        })
    }

    /// Keyboard focus ring paired with a soft background fill for quiet editable
    /// numbers (page, zoom) so keyboard users see that the value can be typed into.
    fn keyboard_control_fill(self, theme: Theme, fill: Hsla) -> Self {
        self.focusable().tab_stop(true).focus_visible(move |style| {
            style.bg(fill).shadow(vec![
                BoxShadow::new(px(0.), px(0.), theme.primary)
                    .spread_radius(px(2.))
                    .inset(),
            ])
        })
    }
}

impl KeyboardControl for gpui::Stateful<gpui::Div> {}

/// The workspace colours of one mode, each taken from Stable's token of the
/// same role (`ui::tokens`, generated from main.css).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// `--app-toolbar-bg`: toolbar, sidebar and window chrome.
    pub chrome: Hsla,
    /// `--app-document-viewer-bg`: the canvas around the pages.
    pub canvas: Hsla,
    /// `--app-document-page-bg`: document paper, white in both modes.
    pub page: Hsla,
    /// `--app-surface-overlay`: menus, popovers and dialogs.
    pub overlay: Hsla,
    /// `--app-bg-elevated`.
    pub elevated: Hsla,
    /// `--app-text`.
    pub text: Hsla,
    /// `--app-text-highlighted`: typed text.
    pub strong: Hsla,
    /// `--app-text-muted`.
    pub muted: Hsla,
    /// `--app-text-dimmed`: inactive tabs and their controls.
    pub dimmed: Hsla,
    /// `--app-border`.
    pub border: Hsla,
    /// The thin edge of a colour swatch.
    pub swatch_border: Hsla,
    /// `--app-border-accented`: text field outlines.
    pub strong_border: Hsla,
    /// `--app-primary`.
    pub primary: Hsla,
    /// The states of a control on the toolbar, in a panel or on a page (`ui::state`).
    pub bar: StateColors,
    /// The same on the strip of tabs.
    pub strip: StateColors,
    /// The same in menus, popovers, dialogs and cards.
    pub raised: StateColors,
    /// The same for a control inside a row that has states itself.
    pub row: StateColors,
    /// The shown tab of a pane that is not in front (`split-inactive`).
    pub tab_quiet: Hsla,
    /// `--app-tab-divider`: the rule between two tabs that are not shown.
    pub tab_divider: Hsla,
    /// `--app-tabbar-bg`.
    pub tab_bar: Hsla,
    /// `--app-modal-scrim`: behind a modal dialog.
    pub scrim: Hsla,
    /// `--app-error`.
    pub error: Hsla,
    /// The ink on a control filled with `error`.
    pub on_error: Hsla,
    /// `--app-warning-ink` for warning labels and signs.
    pub warning: Hsla,
    /// `--app-info`.
    pub info: Hsla,
    /// `--app-success`.
    pub success: Hsla,
}

/// Sticky note popup colours from Stable's `PdfAnnotationNoteWindow.vue`,
/// tinted by the note's accent colour (`--annotation-note-color`, fallback `--app-warning`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteTheme {
    pub bg: Hsla,
    pub border: Hsla,
    pub title_bg: Hsla,
    pub title_border: Hsla,
    pub text: Hsla,
    pub text_heading: Hsla,
    pub text_secondary: Hsla,
    pub text_dim: Hsla,
    pub text_status: Hsla,
    pub button_border: Hsla,
    pub button_bg: Hsla,
    pub button_fg: Hsla,
    pub delete_border: Hsla,
    pub delete_bg: Hsla,
    pub delete_fg: Hsla,
    pub marker: Hsla,
    pub pin_bg: Hsla,
    pub pin_fg: Hsla,
    pub pin_selected_bg: Hsla,
    pub pin_selected_border: Hsla,
}

/// `color-mix(in srgb, a, b t)`: Stable mixes these tab colours in OKLab; at
/// these near-neutral tokens the two agree within a unit per channel.
fn mix(a: u32, b: u32, t: f32) -> Hsla {
    let channel = |value: u32, shift: u32| ((value >> shift) & 0xff) as f32;
    let blend = |shift| channel(a, shift) * (1. - t) + channel(b, shift) * t;
    let value = ((blend(24).round() as u32) << 24)
        | ((blend(16).round() as u32) << 16)
        | ((blend(8).round() as u32) << 8)
        | 0xff;
    rgba(value).into()
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        let tokens = crate::ui::contrast::palette(dark);
        let color = |value: u32| -> Hsla { rgba(value).into() };
        Self {
            chrome: color(tokens.toolbar_bg),
            canvas: color(tokens.document_viewer_bg),
            page: color(tokens.document_page_bg),
            overlay: color(tokens.surface_overlay),
            elevated: color(tokens.bg_elevated),
            text: color(tokens.text),
            strong: color(tokens.text_highlighted),
            muted: color(tokens.text_muted),
            dimmed: color(tokens.text_dimmed),
            border: color(tokens.border),
            swatch_border: color(tokens.pdf_color_swatch_border).opacity(0.45),
            strong_border: color(tokens.border_accented),
            primary: color(tokens.primary),
            bar: StateColors::bar(&tokens),
            strip: StateColors::strip(&tokens),
            raised: StateColors::raised(&tokens),
            row: StateColors::row(&tokens),
            tab_quiet: mix(tokens.tabbar_bg, tokens.toolbar_bg, 0.20),
            tab_divider: color(tokens.border).opacity(0.55),
            tab_bar: color(tokens.tabbar_bg),
            scrim: color(tokens.modal_scrim),
            error: color(tokens.error),
            on_error: color(tokens.text_inverted),
            warning: color(tokens.warning_ink),
            info: color(tokens.info),
            success: color(tokens.success),
        }
    }

    /// Sticky note popup colours from Stable's `PdfAnnotationNoteWindow.vue`.
    pub fn note(dark: bool, accent_rgb: Option<[u8; 3]>) -> NoteTheme {
        let tokens = crate::ui::contrast::palette(dark);
        let color = |value: u32| -> Hsla { rgba(value).into() };
        if crate::ui::contrast::active() {
            let (window, text) = (color(tokens.bg), color(tokens.text));
            return NoteTheme {
                bg: window,
                border: text,
                title_bg: window,
                title_border: text,
                text,
                text_heading: text,
                text_secondary: text,
                text_dim: text,
                text_status: text,
                button_border: text,
                button_bg: window,
                button_fg: text,
                delete_border: text,
                delete_bg: window,
                delete_fg: text,
                marker: accent_rgb
                    .map_or(text, |[r, g, b]| color(u32::from_be_bytes([r, g, b, 0xff]))),
                pin_bg: window,
                pin_fg: text,
                pin_selected_bg: color(tokens.state_bar_on),
                pin_selected_border: color(tokens.primary),
            };
        }
        let accent = accent_rgb.map_or(tokens.warning, |[r, g, b]| {
            u32::from_be_bytes([r, g, b, 0xff])
        });
        let (
            bg,
            text,
            text_heading,
            text_secondary,
            text_dim,
            text_status,
            button_border,
            button_bg,
            button_fg,
            delete_border,
            delete_bg,
            delete_fg,
        ) = if dark {
            (
                0x3d3520ff,
                0xe8dfc0ff,
                0xf0e8d0ff,
                0xe8dfc0cc,
                0xe8dfc0b8,
                0xe8dfc0ad,
                0x5c503080,
                0x00000038,
                0xe8dfc0ff,
                0xdc505059,
                0x00000038,
                tokens.error,
            )
        } else {
            (
                0xfff5a0ff, 0x2b2206ff, 0x473b08ff, 0x473b08e0, 0x473b08d6, 0x473b08d1, 0x58480747,
                0xffffffb3, 0x3e3307ff, 0xa1171742, 0xffffffb8, 0xa61414ff,
            )
        };
        NoteTheme {
            bg: color(bg),
            border: mix(tokens.border, accent, 0.62),
            title_bg: mix(tokens.bg, accent, 0.18),
            title_border: mix(tokens.border, accent, 0.42),
            text: color(text),
            text_heading: color(text_heading),
            text_secondary: color(text_secondary),
            text_dim: color(text_dim),
            text_status: color(text_status),
            button_border: color(button_border),
            button_bg: color(button_bg),
            button_fg: color(button_fg),
            delete_border: color(delete_border),
            delete_bg: color(delete_bg),
            delete_fg: color(delete_fg),
            marker: color(accent),
            pin_bg: mix(tokens.bg, accent, 0.20),
            pin_fg: mix(tokens.text, accent, 0.58),
            pin_selected_bg: mix(tokens.bg, accent, 0.30),
            pin_selected_border: mix(tokens.border, accent, 0.75),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Theme;
    use gpui::{Hsla, rgba};

    fn hex(value: u32) -> Hsla {
        rgba(value).into()
    }

    /// Stable's resolved values (docs/gpui-next-parity/inventory.md, 2.5 and
    /// Appendix A) where Next's own palette differed or had no colour.
    #[test]
    fn workspace_colours_are_stables_in_both_modes() {
        let (light, dark) = (Theme::new(false), Theme::new(true));
        assert_eq!(light.canvas, hex(0xf3f2efff));
        assert_eq!(dark.canvas, hex(0x191a19ff));
        assert_eq!(light.muted, hex(0x585751ff));
        assert_eq!(light.tab_bar, hex(0xeeede8ff));
        assert_eq!(dark.tab_bar, hex(0x171816ff));
        assert_eq!(light.elevated, hex(0xf5f4f0ff));
        assert_eq!(dark.elevated, hex(0x302f2dff));
        assert_eq!(
            (light.error, dark.error),
            (hex(0xb4000aff), hex(0xffb6b6ff))
        );
        assert_eq!((light.info, dark.info), (hex(0x1052aeff), hex(0x9ecfffff)));
        assert_eq!(
            (light.success, dark.success),
            (hex(0x086724ff), hex(0x68e27dff))
        );
    }

    #[test]
    fn the_modal_scrim_follows_the_mode() {
        assert_eq!(Theme::new(false).scrim, hex(0x1f201e3d));
        assert_eq!(Theme::new(true).scrim, hex(0x0000007a));
    }

    #[test]
    fn document_paper_stays_white_in_dark_mode() {
        let white = hex(0xffffffff);
        assert_eq!(Theme::new(false).page, white);
        assert_eq!(Theme::new(true).page, white);
    }

    #[test]
    fn sticky_note_theme_matches_stables_tokens_in_both_modes() {
        let light = Theme::note(false, Some([0xf5, 0x9e, 0x0b]));
        let dark = Theme::note(true, Some([0xf5, 0x9e, 0x0b]));
        assert_eq!(light.bg, hex(0xfff5a0ff));
        assert_eq!(light.text, hex(0x2b2206ff));
        assert_eq!(light.text_heading, hex(0x473b08ff));
        assert_eq!(light.delete_fg, hex(0xa61414ff));
        assert_eq!(dark.bg, hex(0x3d3520ff));
        assert_eq!(dark.text, hex(0xe8dfc0ff));
        assert_eq!(dark.text_heading, hex(0xf0e8d0ff));
        assert_eq!(dark.delete_fg, hex(0xffb6b6ff));
        // Header and pin tints follow the note's accent colour.
        let blue = Theme::note(false, Some([0x25, 0x63, 0xeb]));
        assert_ne!(light.title_bg, blue.title_bg);
        assert_ne!(light.border, blue.border);
        assert_ne!(light.pin_bg, blue.pin_bg);
        assert_ne!(light.pin_fg, blue.pin_fg);
        assert_ne!(light.pin_selected_bg, blue.pin_selected_bg);
        assert_ne!(light.pin_selected_border, blue.pin_selected_border);
        assert_ne!(light.pin_selected_bg, light.pin_bg);
        assert_ne!(light.pin_selected_border, light.border);
    }
}
