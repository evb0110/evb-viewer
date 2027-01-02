//! Printed page labels (A15): the PDF `/PageLabels` ranges the engine's
//! `readCatalog` reports, formatted and looked up as `pdfPageLabels.ts` and
//! `pdfPageLabelFormatting.ts` do. A document without labels, or with only
//! the implicit decimal 1, 2, 3, takes ordinals alone.
pub mod plan;
mod snapshot;

use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

const DISPLAY_CHARS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperLetters,
    LowerLetters,
}

/// One canonical range: pages `start_page..=end_page` labelled `prefix`
/// followed by numbers from `start_number` in `style` (none: the prefix).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Segment {
    start_page: usize,
    end_page: usize,
    style: Option<Style>,
    prefix: String,
    start_number: u64,
}

/// One range of the engine's catalog report, zero-based page index.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogRange {
    page_index: u64,
    #[serde(default)]
    style: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    start: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageLabels {
    // Snapshots cross the MCP bridge without copying every range on the UI thread.
    segments: std::sync::Arc<[Segment]>,
    /// The labels differ from the saved file's (M18).
    dirty: bool,
    widest_label: usize,
}

fn roman(mut number: u64, upper: bool) -> String {
    let mut text = "M".repeat((number / 1000) as usize);
    number %= 1000;
    for (value, numeral) in [
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ] {
        while number >= value {
            text.push_str(numeral);
            number -= value;
        }
    }
    if upper { text } else { text.to_lowercase() }
}

pub(crate) fn parse_roman(text: &str) -> Option<u64> {
    if text.is_empty() || !text.chars().all(|c| "ivxlcdmIVXLCDM".contains(c)) {
        return None;
    }
    let value = |c: char| match c.to_ascii_uppercase() {
        'I' => 1,
        'V' => 5,
        'X' => 10,
        'L' => 50,
        'C' => 100,
        'D' => 500,
        _ => 1000,
    };
    let chars: Vec<char> = text.chars().collect();
    let mut total: i64 = 0;
    for (index, c) in chars.iter().enumerate() {
        let current = value(*c);
        let next = chars.get(index + 1).map_or(0, |c| value(*c));
        total += if current < next { -current } else { current };
    }
    // Only the canonical spelling counts, as `parseRoman` checks.
    let upper = text != text.to_lowercase();
    (total >= 1 && roman(total as u64, upper) == text).then_some(total as u64)
}

fn parse_letters(text: &str) -> Option<u64> {
    let first = text.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let lower = first.to_ascii_lowercase();
    if !text.chars().all(|c| c.to_ascii_lowercase() == lower) {
        return None;
    }
    Some((text.len() as u64 - 1) * 26 + u64::from(lower as u8 - b'a') + 1)
}

/// `shorten`: at most `limit` graphemes, then an ellipsis.
fn shorten(text: &str, limit: usize) -> String {
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    if graphemes.len() > limit {
        format!("{}…", graphemes[..limit].concat())
    } else {
        text.to_owned()
    }
}

impl Segment {
    fn from_range(range: &crate::history::metadata::LabelRange, end_page: usize) -> Self {
        Self {
            start_page: range.start_page as usize,
            end_page,
            style: range.style.as_deref().map(|style| match style {
                "R" => Style::UpperRoman,
                "r" => Style::LowerRoman,
                "A" => Style::UpperLetters,
                "a" => Style::LowerLetters,
                _ => Style::Decimal,
            }),
            prefix: range.prefix.clone(),
            start_number: range.start_number,
        }
    }

    /// `getLabelParts`: the prefix and the numbering as text repeated a
    /// number of times, so a label of millions of letters is never built.
    fn parts(&self, page: usize) -> Vec<(String, u64)> {
        let number = (self.start_number + (page - self.start_page) as u64).max(1);
        let mut parts = vec![(self.prefix.clone(), 1)];
        match self.style {
            None => {}
            Some(Style::Decimal) => parts.push((number.to_string(), 1)),
            Some(style @ (Style::UpperLetters | Style::LowerLetters)) => {
                let base = if style == Style::UpperLetters {
                    b'A'
                } else {
                    b'a'
                };
                let letter = char::from(base + ((number - 1) % 26) as u8);
                parts.push((letter.to_string(), (number - 1) / 26 + 1));
            }
            Some(style @ (Style::UpperRoman | Style::LowerRoman)) => {
                let upper = style == Style::UpperRoman;
                parts.push((if upper { "M" } else { "m" }.to_owned(), number / 1000));
                let rest = number % 1000;
                if rest > 0 {
                    parts.push((roman(rest, upper), 1));
                }
            }
        }
        parts.retain(|(text, repeat)| !text.is_empty() && *repeat > 0);
        parts
    }

    /// `pageLabelMatchesText`: the label equals `text`, ignoring case when
    /// `folded`, compared without building a label longer than the text.
    fn matches(&self, page: usize, text: &str, folded: bool) -> bool {
        let fold = |text: &str| {
            if folded {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let text = fold(text);
        let parts: Vec<(String, u64)> = self
            .parts(page)
            .into_iter()
            .map(|(part, repeat)| (fold(&part), repeat))
            .collect();
        let length: u64 = parts
            .iter()
            .map(|(part, repeat)| part.chars().count() as u64 * repeat)
            .sum();
        if length != text.chars().count() as u64 {
            return false;
        }
        let label: String = parts
            .iter()
            .map(|(part, repeat)| part.repeat(*repeat as usize))
            .collect();
        label == text
    }

    /// `formatPageLabelForDisplay`: short numbering suffixes stay whole so
    /// long prefixes still name distinct pages; everything stops at 64
    /// graphemes and an ellipsis.
    fn display(&self, page: usize) -> String {
        if self.style.is_none() {
            return shorten(&self.prefix, DISPLAY_CHARS);
        }
        let parts = self.parts(page);
        let numbering = &parts[usize::from(!self.prefix.is_empty())..];
        let length: u64 = numbering
            .iter()
            .map(|(part, repeat)| part.chars().count() as u64 * repeat)
            .sum();
        if length <= DISPLAY_CHARS as u64 / 2 {
            let suffix: String = numbering
                .iter()
                .map(|(part, repeat)| part.repeat(*repeat as usize))
                .collect();
            return shorten(&self.prefix, DISPLAY_CHARS - length as usize) + &suffix;
        }
        // Only the head is needed, even when the formula means millions of letters.
        let cap = DISPLAY_CHARS as u64 + 1;
        let head: String = std::iter::once(shorten(&self.prefix, DISPLAY_CHARS + 1))
            .chain(
                numbering
                    .iter()
                    .map(|(part, repeat)| part.repeat((*repeat).min(cap) as usize)),
            )
            .collect();
        shorten(&head, DISPLAY_CHARS)
    }

    fn parse(&self, suffix: &str) -> Option<u64> {
        match self.style? {
            Style::Decimal => (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
                .then(|| suffix.parse().ok())
                .flatten(),
            Style::UpperRoman | Style::LowerRoman => parse_roman(suffix),
            Style::UpperLetters | Style::LowerLetters => parse_letters(suffix),
        }
    }

    fn last_number(&self) -> u64 {
        self.start_number + (self.end_page - self.start_page) as u64
    }

    /// The page `number` names in this segment, if it is one of its pages.
    fn page_of(&self, number: u64) -> Option<usize> {
        let offset = usize::try_from(number.checked_sub(self.start_number)?).ok()?;
        let page = self.start_page.checked_add(offset)?;
        (page <= self.end_page).then_some(page)
    }

    /// `findPageByPresentedLabel`'s candidates: pages whose shown label may
    /// be the shortened `input`, at most a few thousand per segment.
    fn presented_candidates(&self, input: &str, folded: bool) -> Vec<usize> {
        let mut pages = Vec::new();
        let Some(style) = self.style else {
            pages.extend([self.start_page, self.start_page + 1]);
            return pages;
        };
        let suffix = input.rsplit_once('…').map_or(input, |(_, after)| after);
        let suffix = if folded {
            suffix.to_lowercase()
        } else {
            suffix.to_owned()
        };
        if let Some(number) = self.parse(&suffix) {
            pages.extend(self.page_of(number));
        }
        if !input.ends_with('…') {
            return pages;
        }
        let last = self.last_number();
        match style {
            Style::UpperLetters | Style::LowerLetters => {
                // Once the repeated letters fill the head, every later cycle looks the same.
                for residue in 0..26_u64 {
                    let aligned =
                        self.start_number + (residue + 26 - (self.start_number - 1) % 26) % 26;
                    let first = (26 * 32 + residue + 1).max(aligned);
                    let mut number = first;
                    while number <= (first + 65 * 26).min(last) {
                        pages.extend(self.page_of(number));
                        number += 26;
                    }
                }
            }
            Style::UpperRoman | Style::LowerRoman => {
                // Each remainder repeats every thousand; the head settles within 65 thousands.
                for first in self.start_number..=last.min(self.start_number + 999) {
                    let remainder = first % 1000;
                    let suffix_length = if remainder == 0 {
                        0
                    } else {
                        roman(remainder, true).len() as u64
                    };
                    let thousands = (first / 1000).max(33_u64.saturating_sub(suffix_length));
                    let mut step = thousands;
                    while step <= (thousands + 65).min((last - remainder) / 1000) {
                        pages.extend(self.page_of(step * 1000 + remainder));
                        step += 1;
                    }
                }
            }
            Style::Decimal => {}
        }
        pages
    }
}

impl PageLabels {
    /// The labels in an engine catalog report's `pageLabels`. A report that
    /// does not parse leaves the ordinals.
    pub fn from_report(report: serde_json::Value, total: usize) -> Self {
        serde_json::from_value::<Vec<CatalogRange>>(report)
            .map(|ranges| Self::new(&ranges, total))
            .unwrap_or_default()
    }

    /// Canonical segments of `ranges` over `total` pages, as
    /// `normalizePageLabelRanges` and `buildPageLabelSegments` make them.
    pub fn new(ranges: &[CatalogRange], total: usize) -> Self {
        let total_pages = u32::try_from(total).unwrap_or(u32::MAX);
        let ranges: Vec<_> = ranges
            .iter()
            .filter_map(|row| {
                let start_page = u32::try_from(row.page_index.checked_add(1)?).ok()?;
                (start_page <= total_pages).then(|| crate::history::metadata::LabelRange {
                    start_page,
                    prefix: row.prefix.clone().unwrap_or_default(),
                    style: row.style.clone(),
                    start_number: row.start.unwrap_or(1),
                })
            })
            .collect();
        Self::from_ranges(&ranges, total)
    }

    /// The labels of the one-based ranges in document history.
    pub fn from_ranges(ranges: &[crate::history::metadata::LabelRange], total: usize) -> Self {
        let ranges =
            crate::history::metadata::canonical(ranges, u32::try_from(total).unwrap_or(u32::MAX));
        let segments: Vec<_> = ranges
            .iter()
            .enumerate()
            .map(|(index, range)| {
                let end = ranges
                    .get(index + 1)
                    .map_or(total, |next| next.start_page as usize - 1);
                Segment::from_range(range, end)
            })
            .collect();
        let implicit = matches!(segments.as_slice(), [only]
            if only.style == Some(Style::Decimal) && only.prefix.is_empty() && only.start_number == 1);
        let widest_label = if implicit {
            0
        } else {
            segments
                .iter()
                .map(|segment| {
                    let end = segment.end_page;
                    let start =
                        if matches!(segment.style, Some(Style::UpperRoman | Style::LowerRoman)) {
                            // Roman numerals repeat their final digits every 1000 pages.
                            segment.start_page.max(end.saturating_sub(999))
                        } else {
                            end
                        };
                    (start..=end)
                        .map(|page| segment.display(page).trim().graphemes(true).count())
                        .max()
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0)
        };
        Self {
            segments: if implicit {
                Default::default()
            } else {
                segments.into()
            },
            dirty: false,
            widest_label,
        }
    }

    /// These labels, marked as differing from the saved file's or not.
    pub fn with_dirty(self, dirty: bool) -> Self {
        Self { dirty, ..self }
    }

    /// The labels differ from the ordinals.
    pub fn present(&self) -> bool {
        !self.segments.is_empty()
    }

    /// Cheap identity check for caches keyed on a document's printed labels.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.segments, &other.segments)
            || (self.segments.is_empty() && other.segments.is_empty())
    }

    pub(crate) fn widest_label(&self) -> usize {
        self.widest_label
    }

    /// With tabular digits the last occurrence of each letter or Roman
    /// remainder is at least as wide as its earlier occurrences.
    pub(crate) fn width_candidates(&self) -> impl Iterator<Item = (String, usize)> + '_ {
        self.segments.iter().flat_map(|segment| {
            let end = segment.end_page;
            let cycle = match segment.style {
                Some(Style::UpperRoman | Style::LowerRoman) => 1000,
                Some(Style::UpperLetters | Style::LowerLetters) => 26,
                // The toolbar hides a literal equal to its ordinal only on
                // that one sheet. Its predecessor still needs both numbers.
                None if segment.prefix.trim() == end.to_string() => 2,
                _ => 1,
            };
            (segment.start_page.max(end.saturating_sub(cycle - 1))..=end)
                .map(move |page| (segment.display(page), page))
        })
    }

    /// Preserve the source prefix, bounding only synthetic repetitions
    /// (a PDF can specify millions of identical letters).
    pub(crate) fn description(&self, page: usize) -> Option<String> {
        let segment = self.segment(page)?;
        let mut text = String::new();
        for (part, times) in segment.parts(page) {
            text.push_str(&part.repeat(times.min(4096) as usize));
            if times > 4096 {
                text.push('…');
                break;
            }
        }
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn segment(&self, page: usize) -> Option<&Segment> {
        let index = self
            .segments
            .partition_point(|segment| segment.start_page <= page);
        self.segments
            .get(index.checked_sub(1)?)
            .filter(|segment| page <= segment.end_page)
    }

    /// The printed label of `page` as the page indicator shows it
    /// (`getVisiblePageLabel`).
    pub fn label(&self, page: usize) -> Option<String> {
        let label = self.segment(page)?.display(page);
        let label = label.trim();
        (!label.is_empty()).then(|| label.to_owned())
    }

    /// The printed label of `page` when it differs from the PDF page number.
    pub fn distinct_label(&self, page: usize) -> Option<String> {
        self.label(page).filter(|label| *label != page.to_string())
    }

    /// The printed label of `page` and its `" (ordinal)"` suffix when they differ,
    /// or the PDF ordinal with an empty suffix.
    pub fn printed_parts(&self, page: usize) -> (String, String) {
        match self.distinct_label(page) {
            Some(label) => (label, format!(" ({page})")),
            None => (page.to_string(), String::new()),
        }
    }

    /// The printed label of `page` with its PDF number, e.g. `"1 (13)"`,
    /// or the PDF number alone where they are the same.
    pub fn printed_page(&self, page: usize) -> String {
        let (mut primary, suffix) = self.printed_parts(page);
        primary.push_str(&suffix);
        primary
    }

    /// A shortened label names a page only when exactly one page shows it.
    fn find_presented(&self, input: &str, folded: bool) -> Option<usize> {
        let fold = |text: &str| {
            if folded {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let candidate = fold(input);
        let mut found = None;
        for segment in self.segments.iter() {
            for page in segment.presented_candidates(input, folded) {
                if !(segment.start_page..=segment.end_page).contains(&page)
                    || fold(&segment.display(page)) != candidate
                {
                    continue;
                }
                if found.is_some_and(|other| other != page) {
                    return None;
                }
                found = Some(page);
            }
        }
        found
    }

    /// Exact label matches, without navigation's fallback to physical ordinals.
    pub(crate) fn matching_pages<'a>(
        &'a self,
        input: &'a str,
        folded: bool,
    ) -> impl Iterator<Item = usize> + 'a {
        let fold = move |text: &str| {
            if folded {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let candidate = fold(input);
        self.segments
            .iter()
            .filter_map(move |segment| {
                if segment.style.is_none() {
                    return (fold(&segment.prefix) == candidate)
                        .then_some(segment.start_page..=segment.end_page);
                }
                let (head, suffix) = input.split_at_checked(segment.prefix.len())?;
                if fold(head) != fold(&segment.prefix) {
                    return None;
                }
                let page = segment.page_of(segment.parse(&fold(suffix))?)?;
                segment.matches(page, input, folded).then_some(page..=page)
            })
            .flatten()
    }

    /// The page an input names, in `findPageByPageLabelInput`'s order: an
    /// exact printed label, the same ignoring case, a shortened label as the
    /// indicator shows it (exact, then ignoring case), then an ordinal.
    pub fn find(&self, input: &str, total: usize) -> Option<usize> {
        let input = input.trim();
        if input.is_empty() {
            return None;
        }
        self.matching_pages(input, false)
            .next()
            .or_else(|| self.matching_pages(input, true).next())
            .or_else(|| {
                input.contains('…').then(|| {
                    self.find_presented(input, false)
                        .or_else(|| self.find_presented(input, true))
                })?
            })
            .or_else(|| {
                let digits = crate::ui::number_field::page_digits(input)?;
                if digits != input
                    && let Some(page) = self.matching_pages(&digits, false).next()
                {
                    return Some(page);
                }
                let page = digits.parse().ok()?;
                (1..=total).contains(&page).then_some(page)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(page_index: u64, style: Option<&str>, prefix: &str, start: u64) -> CatalogRange {
        CatalogRange {
            page_index,
            style: style.map(str::to_owned),
            prefix: (!prefix.is_empty()).then(|| prefix.to_owned()),
            start: Some(start),
        }
    }

    // Compare CPU cost, not wall time: a busy runner may deschedule this thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn opening_individually_numbered_pages_does_not_scan_every_earlier_label() {
        use crate::history::metadata::Metadata;
        use serde_json::json;

        fn cpu_ns() -> u64 {
            std::fs::read_to_string("/proc/thread-self/schedstat")
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        }

        fn open(total: u32) -> u64 {
            let mut rows: Vec<_> = (2..total)
                .map(|page| json!({"pageIndex": page, "prefix": format!("Leaf {page}")}))
                .collect();
            rows.push(json!({"pageIndex": 1, "style": "r", "start": 3}));
            rows.push(json!({"pageIndex": total, "prefix": "outside"}));
            rows.push(json!({"pageIndex": total - 1, "prefix": "2"}));
            let catalog = json!({"pageLabels": rows});
            let started = cpu_ns();
            let meta = Metadata::from_catalog(&catalog, total);
            let labels = PageLabels::from_ranges(meta.labels.as_ref().unwrap(), total as usize);
            let elapsed = cpu_ns() - started;
            assert_eq!(labels.label(1).as_deref(), Some("1"));
            assert_eq!(labels.label(2).as_deref(), Some("iii"));
            assert_eq!(labels.label(total as usize).as_deref(), Some("2"));
            assert_eq!(labels.find("2", total as usize), Some(total as usize));
            elapsed
        }

        // Eight times the book should cost much less than 64 times the work.
        let small = open(4096).min(open(4096));
        let large = open(32768);
        assert!(large < small * 32, "4096: {small} ns; 32768: {large} ns");
    }

    #[test]
    fn descriptions_keep_long_prefixes_and_bound_synthetic_runs() {
        let prefix = "Title".repeat(30);
        let labels = PageLabels::new(&[range(0, Some("D"), &prefix, 1)], 2);
        assert_eq!(labels.description(2).unwrap(), format!("{prefix}2"));
        let letters = PageLabels::new(&[range(0, Some("A"), "", 1_000_000)], 1);
        assert!(letters.description(1).unwrap().ends_with('…'));
    }

    #[test]
    fn twenty_digit_input_finds_only_a_label_the_book_actually_shows() {
        let max = u64::MAX.to_string();
        let labels = PageLabels::new(&[range(1, Some("D"), "", 1)], 3);
        assert_eq!(labels.find(&max, 3), None);
        assert_eq!(labels.find("1", 3), Some(1));
        assert_eq!(labels.find("2", 3), Some(3));

        let labels = PageLabels::new(&[range(0, Some("D"), "", u64::MAX)], 1);
        assert_eq!(labels.find(&max, 1), Some(1));
    }

    #[test]
    fn shortened_label_ending_in_a_twenty_digit_number_still_names_its_page() {
        let max = u64::MAX.to_string();
        let prefix = "Long prefix ".repeat(10);
        let labels = PageLabels::new(&[range(0, Some("D"), &prefix, u64::MAX)], 1);
        let shown = labels.label(1).unwrap();
        assert!(shown.contains('…'));
        assert_eq!(labels.find(&shown, 1), Some(1));
        assert_eq!(labels.find(&format!("…{max}"), 1), None);
    }

    /// Labels shown and inputs resolved as `pdfPageLabels.ts` records them,
    /// long prefixes, shortened labels, numbering past the display head and
    /// ambiguous shortenings included (`tests/fixtures/page-labels.json`).
    #[test]
    fn shown_labels_and_typed_inputs_reproduce_the_typescript_goldens() {
        let goldens: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/page-labels.json")).unwrap();
        let mut checked = 0;
        let mut shortened = 0;
        for case in goldens["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let total = case["total"].as_u64().unwrap() as usize;
            let ranges: Vec<CatalogRange> = case["ranges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|range| CatalogRange {
                    page_index: range["startPage"].as_u64().unwrap() - 1,
                    style: range["style"].as_str().map(str::to_owned),
                    prefix: range["prefix"].as_str().map(str::to_owned),
                    start: range["startNumber"].as_u64(),
                })
                .collect();
            let labels = PageLabels::new(&ranges, total);
            for (index, shown) in case["shown"].as_array().unwrap().iter().enumerate() {
                assert_eq!(
                    labels.label(index + 1).as_deref(),
                    shown.as_str(),
                    "{name} page {}",
                    index + 1
                );
                checked += 1;
            }
            for lookup in case["lookups"].as_array().unwrap() {
                let input = lookup["input"].as_str().unwrap();
                assert_eq!(
                    labels.find(input, total),
                    lookup["page"].as_u64().map(|page| page as usize),
                    "{name} input {input:?}"
                );
                shortened += usize::from(input.contains('…') && !lookup["page"].is_null());
                checked += 1;
            }
        }
        assert!(checked > 1_500, "only {checked} answers checked");
        assert!(
            shortened > 100,
            "only {shortened} shortened labels resolved"
        );
    }

    #[test]
    fn front_matter_in_roman_then_arabic_then_an_appendix() {
        // i–iv, 1–6, A-1, A-2: ten pages of front matter, body and appendix.
        let labels = PageLabels::new(
            &[
                range(0, Some("r"), "", 1),
                range(4, Some("D"), "", 1),
                range(10, Some("D"), "A-", 1),
            ],
            12,
        );
        assert!(labels.present());
        let all: Vec<String> = (1..=12).map(|page| labels.label(page).unwrap()).collect();
        assert_eq!(
            all,
            [
                "i", "ii", "iii", "iv", "1", "2", "3", "4", "5", "6", "A-1", "A-2"
            ]
        );
        assert_eq!(labels.find("iii", 12), Some(3));
        assert_eq!(
            labels.find("III", 12),
            Some(3),
            "case folds after an exact miss"
        );
        assert_eq!(
            labels.find("4", 12),
            Some(8),
            "a printed label wins over the ordinal"
        );
        assert_eq!(labels.find("a-2", 12), Some(12));
        assert_eq!(labels.find("  6 ", 12), Some(10));
        // Boundaries: past the last label, a non-canonical numeral, garbage.
        assert_eq!(
            labels.find("7", 12),
            Some(7),
            "the ordinal 7 is still a page"
        );
        assert_eq!(labels.find("13", 12), None);
        assert_eq!(labels.find("0", 12), None);
        assert_eq!(labels.find("iiii", 12), None);
        assert_eq!(labels.find("v", 12), None, "page v does not exist");
        assert_eq!(labels.find("", 12), None);
    }

    #[test]
    fn implicit_decimal_labels_are_ordinals_and_letters_repeat() {
        let plain = PageLabels::new(&[range(0, Some("D"), "", 1)], 5);
        assert!(!plain.present());
        assert_eq!(plain.find("5", 5), Some(5));
        assert_eq!(plain.find("6", 5), None);
        let letters = PageLabels::new(&[range(0, Some("A"), "", 25)], 4);
        let all: Vec<String> = (1..=4).map(|page| letters.label(page).unwrap()).collect();
        assert_eq!(all, ["Y", "Z", "AA", "BB"]);
        assert_eq!(letters.find("aa", 4), Some(3));
        // A prefix-only range names one page; later pages repeat it.
        let cover = PageLabels::new(
            &[
                CatalogRange {
                    page_index: 0,
                    style: None,
                    prefix: Some("Cover".into()),
                    start: None,
                },
                range(1, Some("D"), "", 1),
            ],
            3,
        );
        assert_eq!(cover.label(1).as_deref(), Some("Cover"));
        assert_eq!(cover.find("cover", 3), Some(1));
        assert_eq!(cover.find("2", 3), Some(3));
    }
}
