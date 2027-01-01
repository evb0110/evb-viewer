//! Provider brand marks and disambiguating initials badges matching Stable's
//! `AssistantProviderIcon.vue` and `assistantModelPicker.ts`.
use crate::{
    assistant::providers::{Driver, Instance},
    shell::theme::Theme,
    ui::tokens,
};
use gpui::{AnyElement, FontWeight, Hsla, div, prelude::*, px, rgba, svg};
use unicode_segmentation::UnicodeSegmentation;

/// T3 Code's Claude brand coral (`#d97757`).
const CLAUDE_MARK_RGBA: u32 = 0xd977_57ff;

pub(crate) fn icon_path(driver: Driver) -> &'static str {
    match driver {
        Driver::Claude => "evb:provider-claude",
        Driver::Pi => "evb:provider-pi",
        Driver::Codex => "evb:provider-openai",
    }
}

pub(crate) fn icon_color(driver: Driver, theme: Theme) -> Hsla {
    match driver {
        #[expect(clippy::disallowed_methods, reason = "to move: colour")]
        Driver::Claude => rgba(CLAUDE_MARK_RGBA).into(),
        Driver::Codex | Driver::Pi => theme.text,
    }
}

/// Adapted from Stable's `instanceInitials` (`assistantModelPicker.ts`):
/// extracts up to two uppercase graphemes from a provider instance label.
pub(crate) fn instance_initials(label: &str) -> String {
    let to_words = |text: &str| -> Vec<String> {
        text.split_whitespace()
            .map(|word| word.trim_matches(['\'', '\u{2019}']))
            .filter(|word| word.chars().next().is_some_and(char::is_alphanumeric))
            .map(str::to_owned)
            .collect()
    };
    let cleaned: String = label
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() || c == '\'' || c == '\u{2019}' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let mut words = to_words(&cleaned);
    if words.len() == 1 {
        let mut split_camel = String::with_capacity(words[0].len() + 4);
        let mut prev_lower = false;
        for c in words[0].chars() {
            if prev_lower && c.is_uppercase() {
                split_camel.push(' ');
            }
            split_camel.push(c);
            prev_lower = c.is_lowercase();
        }
        words = to_words(&split_camel);
    }
    if words.is_empty() {
        return String::new();
    }
    if words.len() == 1 {
        return words[0]
            .graphemes(true)
            .take(2)
            .collect::<String>()
            .to_uppercase();
    }
    words
        .iter()
        .take(2)
        .filter_map(|word| word.graphemes(true).next())
        .collect::<String>()
        .to_uppercase()
}

/// Adapted from Stable's `instanceBadge` (`assistantModelPicker.ts`):
/// shows initials when the instance has an accent colour or shares its driver
/// with another enabled instance.
pub(crate) fn instance_badge(instance: &Instance, instances: &[Instance]) -> String {
    let shared = instances
        .iter()
        .filter(|candidate| {
            candidate.driver == instance.driver && (!instance.enabled || candidate.enabled)
        })
        .count();
    if shared < 2 && instance.accent_color.is_none() {
        return String::new();
    }
    let label = instance.label();
    let own = label
        .split_once(" · ")
        .map(|(_, rest)| rest)
        .filter(|rest| !rest.trim().is_empty())
        .unwrap_or(&label);
    instance_initials(own)
}

/// An accent colour and the black or white that reads better on it
/// (`assistantAccentForegroundColor`).
#[expect(clippy::disallowed_methods, reason = "to move: colour")]
pub(crate) fn accent_colors(accent: &str) -> Option<(Hsla, Hsla)> {
    let value = crate::shell::settings::parse_hex_rgb(accent)?;
    let linear = |shift: u32| {
        let channel = ((value >> shift) & 0xff) as f32 / 255.0;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0);
    let dark_ink = (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05);
    let ink = if dark_ink { 0x0000_00ff } else { 0xffff_ffff };
    Some((rgba((value << 8) | 0xff).into(), rgba(ink).into()))
}

/// Renders the provider SVG mark at `size_px`, with an optional corner badge
/// in the instance's accent colour.
pub(crate) fn render_provider_icon(
    driver: Driver,
    badge: &str,
    accent: Option<&str>,
    size_px: f32,
    theme: Theme,
) -> AnyElement {
    let color = icon_color(driver, theme);
    let (badge_bg, badge_ink, badge_border) = match accent.and_then(accent_colors) {
        Some((fill, ink)) => (fill, ink, fill),
        None => (theme.chrome, theme.muted, theme.border),
    };
    let badge_size = (size_px * 0.72).clamp(11.0, 15.0);
    let badge_font = (size_px * 0.44).clamp(7.0, 9.5);
    div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size_px))
        .child(
            svg()
                .path(icon_path(driver))
                .size(px(size_px))
                .flex_none()
                .text_color(color),
        )
        .when(!badge.is_empty(), |el| {
            el.child(
                div()
                    .absolute()
                    .right(px(-4.0))
                    .bottom(px(-3.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(px(badge_size))
                    .h(px(badge_size))
                    .px(px(2.0))
                    .rounded(px(tokens::RADIUS_FULL))
                    .border_1()
                    .border_color(badge_border)
                    .bg(badge_bg)
                    .text_color(badge_ink)
                    .text_size(px(badge_font))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(badge_size - 2.0))
                    .child(badge.to_owned()),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_colors_reject_malformed_hex_and_expand_shorthand() {
        assert_eq!(accent_colors("#fff"), accent_colors("#ffffff"));
        assert_eq!(accent_colors(" #0aF "), accent_colors("#00aaff"));
        for invalid in [
            "#+12345",
            "#12345",
            "#12345678",
            "#1",
            "#zzzzzz",
            "ffffff",
            "",
        ] {
            assert_eq!(accent_colors(invalid), None, "{invalid:?}");
        }
    }
}
