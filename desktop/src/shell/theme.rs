//! Semantic Folio tokens from app/assets/css/main.css. These apply to the
//! workspace and its controls, never to the document or annotation colors.
use gpui::{BoxShadow, Hsla, StatefulInteractiveElement, Styled, px, rgb};

/// A button or tab with GPUI's standard Enter/Space activation. The ring
/// leaves the control's size and its neighbours' hit targets unchanged.
pub trait KeyboardControl: StatefulInteractiveElement {
    /// Leave the sample colour and its selected border visible.
    fn keyboard_swatch(self, theme: Theme) -> Self {
        self.focusable().tab_stop(true).focus_visible(move |style| {
            style.shadow(vec![
                BoxShadow::new(px(0.), px(0.), theme.chrome).spread_radius(px(1.)),
                BoxShadow::new(px(0.), px(0.), theme.primary).spread_radius(px(3.)),
            ])
        })
    }

    fn keyboard_control(self, theme: Theme) -> Self {
        self.focusable().tab_stop(true).focus_visible(move |style| {
            style
                .bg(theme.selected)
                .text_color(theme.primary)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(0.), theme.primary)
                        .spread_radius(px(2.))
                        .inset(),
                ])
        })
    }
}

impl KeyboardControl for gpui::Stateful<gpui::Div> {}

#[derive(Clone, Copy)]
pub struct Theme {
    pub chrome: Hsla,
    pub canvas: Hsla,
    pub overlay: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub border: Hsla,
    pub primary: Hsla,
    pub selected: Hsla,
    pub warning: Hsla,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        let token = |light, night| rgb(if dark { night } else { light }).into();
        Self {
            chrome: token(0xfcfbf8, 0x222321),
            canvas: token(0xe7e5df, 0x191a19),
            overlay: token(0xfffefd, 0x302f2d),
            text: token(0x302f2d, 0xfcfbf8),
            muted: token(0x585751, 0xc1beb7),
            border: token(0xdcd9d2, 0x454541),
            primary: token(0x384f66, 0xb3cde4),
            selected: token(0xdce8f3, 0x2a3e52),
            warning: token(0x8a3612, 0xffc497),
        }
    }
}
