//! One page range as the reader types it: a page (`7`) or a span (`2-5`, `2–5`, `2—5`, `2..5`),
//! plus sorting and merging physical pages or inclusive spans into runs.
//! Parsing policies for comma lists belong to the callers.

use crate::shell::catalog::Strings;

/// The two ends in the order typed, each within `1..=total`.
pub fn ends(text: &str, total: u32) -> Option<(u32, u32)> {
    let page = |text: &str| {
        let page = crate::ui::number_field::page_digits(text.trim())?
            .parse()
            .ok()?;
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

/// Sorts, deduplicates and merges inclusive page ranges that overlap or touch.
/// Reversed spans are normalized to ascending order; callers that reject reversed input
/// validate before calling.
pub fn merge_ranges(ranges: impl IntoIterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = ranges
        .into_iter()
        .map(|(first, last)| (first.min(last), first.max(last)))
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (first, last) in ranges {
        match merged.last_mut() {
            Some(previous) if first <= previous.1.saturating_add(1) => {
                previous.1 = previous.1.max(last);
            }
            _ => merged.push((first, last)),
        }
    }
    merged
}

/// Collapses physical pages into sorted, deduplicated inclusive runs.
pub fn runs(pages: impl IntoIterator<Item = u32>) -> Vec<(u32, u32)> {
    merge_ranges(pages.into_iter().map(|page| (page, page)))
}

/// Formats inclusive `(first, last)` runs using `dash` between range ends, `sep` between runs,
/// and `num` to format each page number.
pub fn format_runs(
    runs: impl IntoIterator<Item = (u32, u32)>,
    dash: &str,
    sep: &str,
    mut num: impl FnMut(u32) -> String,
) -> String {
    let mut out = String::new();
    for (first, last) in runs {
        if !out.is_empty() {
            out.push_str(sep);
        }
        out.push_str(&num(first));
        if first != last {
            out.push_str(dash);
            out.push_str(&num(last));
        }
    }
    out
}

/// What a notice says of `pages`: at most `limit` runs (`2, 4–6`), and how many pages they name.
pub fn listed(pages: &[u32], limit: usize, strings: &Strings) -> (String, usize) {
    let mut runs = runs(pages.iter().copied());
    runs.truncate(limit);
    let named = runs
        .iter()
        .map(|&(first, last)| (last - first) as usize + 1);
    let named = named.sum();
    let text = format_runs(runs, "–", ", ", |n| strings.format_uint(u64::from(n)));
    (format!("\u{2068}{text}\u{2069}"), named)
}

/// As `listed`, with the number of the other pages when there are `total`.
pub fn listed_of(pages: &[u32], total: usize, strings: &Strings) -> String {
    let (listed, named) = listed(pages, 20, strings);
    if named >= total {
        return listed;
    }
    strings
        .text("scanCleanup.sourceTextOmittedMorePages")
        .replace("{pages}", &listed)
        .replace("{remaining}", &strings.format_uint((total - named) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_sort_deduplicate_and_collapse_adjacent_pages() {
        assert_eq!(runs([]), vec![]);
        assert_eq!(runs([5, 1, 2, 3, 2, 7]), vec![(1, 3), (5, 5), (7, 7)]);
        assert_eq!(
            runs([u32::MAX, u32::MAX - 1]),
            vec![(u32::MAX - 1, u32::MAX)]
        );
    }

    #[test]
    fn merge_ranges_sorts_and_joins_overlapping_or_touching_spans() {
        assert_eq!(merge_ranges([]), vec![]);
        assert_eq!(
            merge_ranges([(8, 10), (1, 3), (5, 4), (2, 4), (12, 12)]),
            vec![(1, 5), (8, 10), (12, 12)]
        );
    }

    #[test]
    fn arabic_and_persian_numbers_keep_page_rules() {
        let labels = crate::page_labels::PageLabels::default();
        assert_eq!(labels.find("۱۲", 12), Some(12));
        assert_eq!(labels.find("١٢٫٥", 13), None);
        assert_eq!(labels.find("١٣", 12), None);
        assert_eq!(ends("٢–۵", 5), Some((2, 5)));
    }
}
