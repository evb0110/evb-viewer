//! What the application decides about the look of every part.
use crate::theme::Theme;
use gpui::{App, Global};

/// Set it at the start and whenever a choice changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub dark: bool,
}

impl Global for Look {}

impl Look {
    pub fn of(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn theme(self) -> Theme {
        Theme::new(self.dark)
    }
}
