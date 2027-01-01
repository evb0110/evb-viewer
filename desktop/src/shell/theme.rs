//! Semantic Folio tokens from app/assets/css/main.css. These apply to the
//! workspace and its controls, never to the document or annotation colors.
use crate::ui::state::{StateColors, focus_ring};
use gpui::{Hsla, StatefulInteractiveElement, Styled, rgba};

/// A button or tab with GPUI's standard Enter/Space activation. The ring
/// leaves the control's size, its neighbours' hit targets and the look of its
/// state (`ui::state`) unchanged.
pub trait KeyboardControl: StatefulInteractiveElement {
    /// Keep the focused button in place while disabled, but skip it on the way in.
    fn keyboard_button(
        self,
        theme: Theme,
        colors: StateColors,
        enabled: Option<crate::ui::Held>,
    ) -> Self
    where
        Self: crate::ui::ControlStates,
    {
        let button = self.keyboard_control(theme);
        if let Some(held) = enabled {
            button
                .control_states(colors, held)
                .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                    window.prevent_default()
                })
        } else {
            button
                .tab_stop(false)
                .opacity(crate::ui::tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        }
    }

    /// Leave the sample colour and its selected border visible.
    fn keyboard_swatch(self, focus: &gpui::FocusHandle, theme: Theme) -> Self {
        self.track_focus(focus)
            .focus_visible(move |style| style.shadow(crate::ui::swatch::focus_ring(theme)))
    }

    /// Enter and Space belong to this control and not to the form or list around it. GPUI turns
    /// them into one click, on release, so a control needs no other listener for them.
    fn keeps_press_keys(self) -> Self {
        self.on_key_down(|event, _, cx| {
            let keystroke = &event.keystroke;
            if matches!(keystroke.key.as_str(), "enter" | "space")
                && !keystroke.modifiers.modified()
            {
                cx.stop_propagation();
            }
        })
    }

    fn keyboard_control(self, theme: Theme) -> Self {
        self.focusable()
            .tab_stop(true)
            .focus_visible(move |style| style.shadow(focus_ring(theme, 1., None)))
    }

    /// Keyboard focus ring paired with a soft background fill for quiet editable
    /// numbers (page, zoom) so keyboard users see that the value can be typed into.
    fn keyboard_control_fill(self, theme: Theme, fill: Hsla) -> Self {
        self.focusable()
            .tab_stop(true)
            .focus_visible(move |style| style.bg(fill).shadow(focus_ring(theme, 1., None)))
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
    /// `--app-bg`: pages of settings and tools.
    pub bg: Hsla,
    /// `--app-bg-muted`: quiet fills.
    pub bg_muted: Hsla,
    /// `--app-bg-accented`.
    pub bg_accented: Hsla,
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
    /// The outline of a field or stage.
    pub field_border: Hsla,
    /// `--app-primary`.
    pub primary: Hsla,
    pub primary_hover: Hsla,
    /// The ink on a control filled with `primary`.
    pub on_primary: Hsla,
    pub scrollbar_thumb: Hsla,
    /// The states of a control on the toolbar, in a panel or on a page (`ui::state`).
    pub bar: StateColors,
    /// The same on the strip of tabs.
    pub strip: StateColors,
    /// The same in menus, popovers, dialogs and cards.
    pub raised: StateColors,
    /// The same for a control inside a row that has states itself.
    pub row: StateColors,
    /// The shown tab of every pane. In a contrast theme strip and toolbar are one colour.
    pub tab_shown: Hsla,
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

/// Sticky note popup and marker colours derived from the note's chosen colour
/// (`--annotation-note-color`, fallback `--app-warning`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteTheme {
    pub bg: Hsla,
    pub border: Hsla,
    /// Outer contrasting outline drawn around `border` in dark contrast themes so the
    /// card edge stays visible over white and cream document paper.
    pub card_outer_border: Option<Hsla>,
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
    pub button_states: StateColors,
    pub pin_bg: Hsla,
    pub pin_fg: Hsla,
    /// Paper-safe edge colour for unselected pins and dashed connectors on document pages.
    pub pin_border: Hsla,
    pub pin_selected_bg: Hsla,
    pub pin_selected_border: Hsla,
}

/// Converts an opaque `0xRRGGBBAA` colour into `(hue, saturation, lightness)` in `0.0..=1.0`.
fn rgb_to_hsl(color: u32) -> (f32, f32, f32) {
    let hsla = Hsla::from(rgba(color));
    (hsla.h, hsla.s, hsla.l)
}

/// Packs an opaque `Hsla` colour into `0xRRGGBBFF`.
fn hsla_to_u32(color: Hsla) -> u32 {
    let rgb = gpui::Rgba::from(Hsla { a: 1.0, ..color });
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    u32::from_be_bytes([byte(rgb.r), byte(rgb.g), byte(rgb.b), 0xff])
}

/// Finds the colour of `(hue, saturation)` whose WCAG relative luminance matches `target_lum`.
/// Luminance increases monotonically with HSL lightness, so binary search preserves the chosen
/// hue and saturation while guaranteeing contrast on every possible accent colour.
fn tint_at_luminance(hue: f32, saturation: f32, target_lum: f32) -> u32 {
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..20 {
        let mid = 0.5 * (lo + hi);
        let packed = hsla_to_u32(gpui::hsla(hue, saturation, mid, 1.0));
        if crate::ui::contrast::luminance(packed) < target_lum {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hsla_to_u32(gpui::hsla(hue, saturation, 0.5 * (lo + hi), 1.0))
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
            bg: color(tokens.bg),
            bg_muted: color(tokens.bg_muted),
            bg_accented: color(tokens.bg_accented),
            elevated: color(tokens.bg_elevated),
            text: color(tokens.text),
            strong: color(tokens.text_highlighted),
            muted: color(tokens.text_muted),
            dimmed: color(tokens.text_dimmed),
            border: color(tokens.border),
            swatch_border: color(tokens.pdf_color_swatch_border).opacity(0.45),
            strong_border: color(tokens.border_accented),
            field_border: color(tokens.field_border),
            primary: color(tokens.primary),
            primary_hover: color(tokens.primary_hover),
            on_primary: color(tokens.primary_fg),
            scrollbar_thumb: color(tokens.scrollbar_thumb),
            bar: StateColors::bar(&tokens),
            strip: StateColors::strip(&tokens),
            raised: StateColors::raised(&tokens),
            row: StateColors::row(&tokens),
            tab_shown: color(if crate::ui::contrast::active() {
                tokens.state_strip_on
            } else {
                tokens.toolbar_bg
            }),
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

    /// One colour for the whole note: the open card takes light tints of the
    /// chosen colour in the light theme and dark tints in the dark theme, while
    /// pins on white paper stay light with a dark icon in both modes, text stays
    /// near black or near white, and Windows contrast themes keep system colours.
    pub fn note(dark: bool, accent_rgb: Option<[u8; 3]>) -> NoteTheme {
        let tokens = crate::ui::contrast::palette(dark);
        let color = |value: u32| -> Hsla { rgba(value).into() };
        let button_states = StateColors::note_header(dark, &tokens);
        if crate::ui::contrast::active() {
            let (window, text) = (color(tokens.bg), color(tokens.text));
            let dark_contrast = crate::ui::contrast::is_dark(dark);
            let paper_edge = if dark_contrast { window } else { text };
            return NoteTheme {
                bg: window,
                border: text,
                card_outer_border: dark_contrast.then_some(window),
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
                button_states,
                pin_bg: window,
                pin_fg: text,
                pin_border: paper_edge,
                pin_selected_bg: color(tokens.state_bar_on),
                pin_selected_border: paper_edge,
            };
        }
        // Pins sit on document paper, which stays white in dark mode, so pins
        // keep light tints with a dark icon in both modes.
        let pin_accent = accent_rgb.map_or(crate::ui::tokens::LIGHT.warning, |[r, g, b]| {
            u32::from_be_bytes([r, g, b, 0xff])
        });
        let (pin_h, pin_s, _) = rgb_to_hsl(pin_accent);
        let pin_bg = color(tint_at_luminance(pin_h, (pin_s * 0.88).min(0.88), 0.84));
        let pin_fg = color(tint_at_luminance(pin_h, (pin_s * 0.25).min(0.25), 0.035));
        let pin_border = color(tint_at_luminance(pin_h, (pin_s * 0.85).min(0.85), 0.20));
        let pin_selected_bg = color(tint_at_luminance(pin_h, (pin_s * 0.90).min(0.90), 0.70));
        let pin_selected_border = color(tint_at_luminance(pin_h, (pin_s * 0.90).min(0.90), 0.13));

        let accent = accent_rgb.map_or(tokens.warning, |[r, g, b]| {
            u32::from_be_bytes([r, g, b, 0xff])
        });
        let (h, s, l) = rgb_to_hsl(accent);
        if dark {
            let bg_lum = 0.025 + 0.025 * l;
            let title_lum = bg_lum + 0.022;
            let border = color(tint_at_luminance(h, (s * 0.78).min(0.78), 0.20));
            NoteTheme {
                bg: color(tint_at_luminance(h, (s * 0.55).min(0.55), bg_lum)),
                border,
                card_outer_border: None,
                title_bg: color(tint_at_luminance(h, (s * 0.65).min(0.65), title_lum)),
                title_border: color(tint_at_luminance(h, (s * 0.60).min(0.60), 0.14)),
                text: color(0xf7f6f2ff),
                text_heading: color(0xffffffff),
                text_secondary: color(0xe2e0d9ff),
                text_dim: color(0xcbc8c0ff),
                text_status: color(0xcbc8c0ff),
                button_border: border.opacity(0.55),
                button_bg: color(0x00000040),
                button_fg: color(0xf7f6f2ff),
                button_states,
                pin_bg,
                pin_fg,
                pin_border,
                pin_selected_bg,
                pin_selected_border,
            }
        } else {
            let bg_lum = 0.84 + 0.08 * l;
            let title_lum = bg_lum - 0.08;
            let border = pin_border;
            NoteTheme {
                bg: color(tint_at_luminance(h, (s * 0.85).min(0.85), bg_lum)),
                border,
                card_outer_border: None,
                title_bg: color(tint_at_luminance(h, (s * 0.90).min(0.90), title_lum)),
                title_border: color(tint_at_luminance(h, (s * 0.65).min(0.65), 0.45)),
                text: color(0x1c1b19ff),
                text_heading: color(0x171816ff),
                text_secondary: color(0x302f2dff),
                text_dim: color(0x454541ff),
                text_status: color(0x454541ff),
                button_border: border.opacity(0.45),
                button_bg: color(0xffffffa6),
                button_fg: color(0x1c1b19ff),
                button_states,
                pin_bg,
                pin_fg,
                pin_border,
                pin_selected_bg,
                pin_selected_border,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Theme;
    use crate::ui::contrast::{luminance, ratio};
    use gpui::{Hsla, Rgba, rgba};

    fn hex(value: u32) -> Hsla {
        rgba(value).into()
    }

    fn opaque(color: Hsla) -> u32 {
        let rgb = Rgba::from(color);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        u32::from_be_bytes([byte(rgb.r), byte(rgb.g), byte(rgb.b), 0xff])
    }

    /// Alpha-composites `fg` over opaque `bg` in sRGB, matching what GPUI paints on screen.
    fn composite(fg: Hsla, bg: u32) -> u32 {
        let fg = Rgba::from(fg);
        let a = fg.a.clamp(0.0, 1.0);
        let [br, bg_c, bb, _] = bg.to_be_bytes();
        let blend = |f: f32, b: u8| {
            ((f * a + (b as f32 / 255.0) * (1.0 - a)).clamp(0.0, 1.0) * 255.0).round() as u8
        };
        u32::from_be_bytes([blend(fg.r, br), blend(fg.g, bg_c), blend(fg.b, bb), 0xff])
    }

    const SAMPLE_NOTE_ACCENTS: [Option<[u8; 3]>; 18] = [
        None,
        Some([0x11, 0x18, 0x27]),
        Some([0xef, 0x44, 0x44]),
        Some([0xf9, 0x73, 0x16]),
        Some([0xff, 0xd4, 0x00]),
        Some([0xf5, 0x9e, 0x0b]),
        Some([0x22, 0xc5, 0x5e]),
        Some([0x06, 0xb6, 0xd4]),
        Some([0x3b, 0x82, 0xf6]),
        Some([0x8b, 0x5c, 0xf6]),
        Some([0xec, 0x48, 0x99]),
        Some([0x00, 0x00, 0x00]),
        Some([0xff, 0xff, 0xff]),
        Some([0x80, 0x80, 0x80]),
        Some([0xff, 0x00, 0x00]),
        Some([0x00, 0xff, 0x00]),
        Some([0x00, 0x00, 0xff]),
        Some([0xff, 0xff, 0x00]),
    ];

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
    fn whole_note_takes_chosen_colour_as_light_or_dark_tints() {
        for dark in [false, true] {
            let amber = Theme::note(dark, Some([0xf5, 0x9e, 0x0b]));
            let blue = Theme::note(dark, Some([0x25, 0x63, 0xeb]));
            let green = Theme::note(dark, Some([0x22, 0xc5, 0x5e]));
            // Body, header, edge and marker all follow the chosen colour.
            assert_ne!(
                amber.bg, blue.bg,
                "body must follow note colour (dark={dark})"
            );
            assert_ne!(
                blue.bg, green.bg,
                "body must follow note colour (dark={dark})"
            );
            assert_ne!(amber.title_bg, blue.title_bg);
            assert_ne!(amber.border, blue.border);
            assert_ne!(amber.title_border, blue.title_border);
            assert_ne!(amber.pin_bg, blue.pin_bg);
            assert_ne!(amber.pin_selected_bg, blue.pin_selected_bg);
            assert_ne!(amber.pin_selected_border, blue.pin_selected_border);
            assert_ne!(amber.bg, amber.title_bg);
            assert_ne!(amber.pin_selected_bg, amber.pin_bg);
            assert_ne!(amber.pin_selected_border, amber.border);
            // Light theme uses light card tints; dark theme uses dark card tints,
            // while pins on white paper stay light in both modes.
            for note in [amber, blue, green] {
                if dark {
                    assert!(
                        luminance(opaque(note.bg)) < 0.12,
                        "dark note body must be dark"
                    );
                    assert!(
                        luminance(opaque(note.title_bg)) < 0.15,
                        "dark header must be dark"
                    );
                } else {
                    assert!(
                        luminance(opaque(note.bg)) > 0.70,
                        "light note body must be light"
                    );
                    assert!(
                        luminance(opaque(note.title_bg)) > 0.65,
                        "light header must be light"
                    );
                }
                assert!(
                    luminance(opaque(note.pin_bg)) > 0.70,
                    "pin on white paper must stay light (dark={dark})"
                );
                assert!(
                    luminance(opaque(note.pin_fg)) < 0.12,
                    "pin icon on light pin must stay dark (dark={dark})"
                );
            }
        }
    }

    #[test]
    fn dark_mode_sticky_note_pins_stay_light_on_white_paper() {
        for accent in SAMPLE_NOTE_ACCENTS {
            let light = Theme::note(false, accent);
            let dark = Theme::note(true, accent);
            assert_eq!(dark.pin_bg, light.pin_bg, "pin_bg differs for {accent:x?}");
            assert_eq!(dark.pin_fg, light.pin_fg, "pin_fg differs for {accent:x?}");
            assert_eq!(
                dark.pin_border, light.pin_border,
                "pin_border differs for {accent:x?}"
            );
            assert_eq!(
                dark.pin_selected_bg, light.pin_selected_bg,
                "pin_selected_bg differs for {accent:x?}"
            );
            assert_eq!(
                dark.pin_selected_border, light.pin_selected_border,
                "pin_selected_border differs for {accent:x?}"
            );
            // Open note card still follows the app's dark mode.
            assert_ne!(dark.bg, light.bg, "card body must follow mode");
            assert!(luminance(opaque(dark.bg)) < 0.12);
        }
    }

    #[test]
    fn note_text_and_buttons_meet_wcag_contrast_for_every_colour() {
        for dark in [false, true] {
            for accent in SAMPLE_NOTE_ACCENTS {
                let note = Theme::note(dark, accent);
                let bg = opaque(note.bg);
                let title_bg = opaque(note.title_bg);
                let button_bg = composite(note.button_bg, title_bg);
                let hover_bg = composite(note.button_states.hover, title_bg);
                let pressed_bg = composite(note.button_states.pressed, title_bg);
                assert_ne!(
                    hover_bg, button_bg,
                    "dark={dark} accent={accent:x?} button hover must differ from rest"
                );
                assert_ne!(
                    pressed_bg, hover_bg,
                    "dark={dark} accent={accent:x?} button pressed must differ from hover"
                );
                for (name, fg, surface) in [
                    ("text", note.text, bg),
                    ("text_status", note.text_status, bg),
                    ("text_heading", note.text_heading, title_bg),
                    ("text_secondary", note.text_secondary, title_bg),
                    ("text_dim", note.text_dim, title_bg),
                    ("button_fg", note.button_fg, button_bg),
                    ("button_fg_hover", note.button_fg, hover_bg),
                    ("button_fg_pressed", note.button_fg, pressed_bg),
                    ("pin_fg", note.pin_fg, opaque(note.pin_bg)),
                    ("pin_fg_selected", note.pin_fg, opaque(note.pin_selected_bg)),
                ] {
                    let c = ratio(composite(fg, surface), surface);
                    assert!(
                        c >= 4.5,
                        "dark={dark} accent={accent:x?} {name} contrast {c:.2} < 4.5"
                    );
                }
            }
        }
    }

    #[test]
    fn note_marker_edge_and_icon_reach_contrast_3_on_white_and_cream_paper() {
        // White paper and warm cream / aged book papers.
        const PAPERS: [(&str, u32); 3] = [
            ("white", 0xffffffff),
            ("cream", 0xf4ecd8ff),
            ("aged-cream", 0xefe6d0ff),
        ];
        for dark in [false, true] {
            for accent in SAMPLE_NOTE_ACCENTS {
                let note = Theme::note(dark, accent);
                for (paper_name, paper) in PAPERS {
                    let edge = composite(note.pin_border, paper);
                    let edge_ratio = ratio(edge, paper);
                    assert!(
                        edge_ratio >= 3.0,
                        "dark={dark} accent={accent:x?} unselected edge on {paper_name} is {edge_ratio:.2} < 3.0"
                    );

                    let selected_edge = composite(note.pin_selected_border.opacity(0.92), paper);
                    let selected_edge_ratio = ratio(selected_edge, paper);
                    assert!(
                        selected_edge_ratio >= 3.0,
                        "dark={dark} accent={accent:x?} selected edge on {paper_name} is {selected_edge_ratio:.2} < 3.0"
                    );

                    let pin_bg = composite(note.pin_bg, paper);
                    let icon_ratio = ratio(composite(note.pin_fg, pin_bg), pin_bg);
                    assert!(
                        icon_ratio >= 3.0,
                        "dark={dark} accent={accent:x?} unselected icon on {paper_name} is {icon_ratio:.2} < 3.0"
                    );

                    let selected_bg = composite(note.pin_selected_bg.opacity(0.92), paper);
                    let selected_icon = composite(note.pin_fg.opacity(0.92), selected_bg);
                    let selected_icon_ratio = ratio(selected_icon, selected_bg);
                    assert!(
                        selected_icon_ratio >= 3.0,
                        "dark={dark} accent={accent:x?} selected icon on {paper_name} is {selected_icon_ratio:.2} < 3.0"
                    );
                }
            }
        }
    }
}
