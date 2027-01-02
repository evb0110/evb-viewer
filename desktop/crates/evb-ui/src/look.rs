//! What the application decides about the look of every part.
use crate::{theme::Theme, tokens};
use gpui::{App, Global, Pixels, Window, px};

/// Set it at the start and whenever a choice changes.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub dark: bool,
    /// Ask [`Look::scale`]: the size can depend on the display of a window.
    pub size: Size,
    pub mono: &'static str,
    pub display: &'static str,
    /// The decimal separator of typed and shown numbers.
    pub decimal: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub enum Size {
    Fixed(f32),
    /// Controls by the scale of the display a window is on, text by the system's own size. `text` is
    /// how much larger the system wants text (1 is normal), and controls grow with it.
    PerDisplay {
        controls: fn(f32) -> f32,
        text: f32,
    },
}

impl Default for Look {
    fn default() -> Self {
        Self {
            dark: false,
            size: Size::Fixed(1.),
            mono: tokens::FONT_MONO[0],
            display: tokens::FONT_UI[0],
            decimal: ".",
        }
    }
}

impl Global for Look {}

impl Look {
    pub fn of(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn theme(self) -> Theme {
        Theme::new(self.dark)
    }

    /// The size of controls in `window`. Two windows on two displays each have their own.
    pub fn scale(self, window: &Window) -> f32 {
        self.scale_at(window.scale_factor())
    }

    /// The same where only the scale of the window's display is known.
    pub fn scale_at(self, display: f32) -> f32 {
        match self.size {
            Size::Fixed(scale) => scale,
            Size::PerDisplay { controls, text } => controls(display) * text,
        }
    }

    /// Text of `size` that follows only a size the reader chose, here or in the system.
    pub fn font_px(self, size: f32) -> Pixels {
        px(size * self.text_scale())
    }

    pub fn text_scale(self) -> f32 {
        match self.size {
            Size::Fixed(scale) => scale,
            Size::PerDisplay { text, .. } => text,
        }
    }
}
