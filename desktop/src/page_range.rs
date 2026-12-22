//! One page range as the reader types it: a page (`7`) or a span (`2-5`, `2–5`, `2—5`, `2..5`).
//! Lists and their order belong to the callers.

/// The two ends in the order typed, each within `1..=total`.
pub fn ends(text: &str, total: u32) -> Option<(u32, u32)> {
    let page = |text: &str| {
        let text = text.trim();
        // `parse` alone also takes a plus sign.
        let page = text.bytes().all(|byte| byte.is_ascii_digit());
        let page = page.then(|| text.parse().ok()).flatten()?;
        (1..=total).contains(&page).then_some(page)
    };
    let text = text.replace(['–', '—'], "-").replace("..", "-");
    let (first, last) = text.split_once('-').unwrap_or((&text, &text));
    Some((page(first)?, page(last)?))
}

/// The span in page order, whichever end was typed first.
pub fn span(text: &str, total: u32) -> Option<(u32, u32)> {
    ends(text, total).map(|(first, last)| (first.min(last), first.max(last)))
}
