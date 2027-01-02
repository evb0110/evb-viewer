//! App bridge for [`evb_ui::field`]: loads the bundled FreeText annotation fonts
//! alongside the crate's `TextField` keybindings, and hosts the platform-shaping
//! test against `crate::probe::SAMPLES`.
#[allow(unused_imports)]
pub use evb_ui::field::{
    Backspace, CancelNote, CancelPage, CancelPassword, CancelSearch, CancelZoom, CommitNote,
    CommitPage, CommitPassword, CommitSearch, CommitZoom, Copy, Cut, Delete, DeleteWordAfter,
    DeleteWordBefore, Down, EditState, End, FONT_SIZE, Field, Home, LINE_HEIGHT, Left, Newline,
    NextMatch, Paste, PreviousMatch, PreviousSearch, Redo, Right, SelectAll, SelectDown, SelectEnd,
    SelectHome, SelectLeft, SelectRight, SelectUp, SelectWordLeft, SelectWordRight, Undo, Up,
    WordLeft, WordRight, any_composing, focused_edit_state, typed_within,
};
use gpui::App;
use std::borrow::Cow;

fn freetext_fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/DejaVuSans.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansHebrew-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../public/fonts/annotation/NotoSansSyriac-Regular.ttf"
        )),
    ]
}

/// Install once at application startup for either the reader or the toolkit probe.
pub fn install(cx: &mut App) {
    if let Err(error) = cx.text_system().add_fonts(freetext_fonts()) {
        log::warn!(target: "probe", "cannot load the FreeText fonts: {error:#}");
    }
    evb_ui::field::install(cx);
}

#[cfg(test)]
pub(crate) fn test_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    // The macOS platform must be created on the main thread; its text
    // system need not be.
    #[cfg(target_os = "macos")]
    let platform_text = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
    // A headless Windows platform has no real text system.
    #[cfg(target_os = "windows")]
    let platform_text = gpui_platform::current_platform(false).text_system();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let platform_text = gpui_platform::current_platform(true).text_system();
    platform_text
}

#[cfg(test)]
mod tests {
    use super::*;
    use evb_ui::text_layout::BaseDirection;
    use gpui::WindowTextSystem;

    /// This platform's GPUI text system (CoreText, DirectWrite or
    /// cosmic-text) shapes the section 8.2 vectors. Every glyph must land in
    /// the cluster the layout gave it, and right-to-left text must wrap in
    /// logical order. CI runs this on every desktop target.
    #[test]
    fn platform_shaping_agrees_with_the_layout() {
        let platform_text = test_text_system();
        let text_system = std::sync::Arc::new(gpui::TextSystem::new(platform_text));
        text_system
            .add_fonts(freetext_fonts())
            .expect("the FreeText faces load");
        let text_system = WindowTextSystem::new(text_system);
        for (name, sample) in crate::probe::SAMPLES {
            for width in [200.0, 240.0, 360.0] {
                for direction in [BaseDirection::Auto, BaseDirection::Ltr, BaseDirection::Rtl] {
                    let check =
                        evb_ui::field::max_glyph_outside(&text_system, sample, width, direction);
                    assert!(
                        check.outside < 0.5,
                        "{name}, {width} px, {direction:?}: {}",
                        check.worst
                    );
                }
            }
        }
        let arabic = crate::probe::SAMPLES[0].1;
        let check =
            evb_ui::field::max_glyph_outside(&text_system, arabic, 200.0, BaseDirection::Auto);
        let (rightmost_start, rightmost_right) = check.rightmost.expect("a first line");
        assert!(check.line_count >= 3);
        assert!(arabic[check.first_range].starts_with("هذا نص"));
        assert_eq!(rightmost_start, 0);
        assert!((rightmost_right - 200.0).abs() < 0.01);
    }
}
