//! Printed page labels (A15): the PDF `/PageLabels` ranges the engine's
//! `readCatalog` reports, formatted and looked up as `pdfPageLabels.ts` and
//! `pdfPageLabelFormatting.ts` do. A document without labels, or with only
//! the implicit decimal 1, 2, 3, takes ordinals alone.
use serde::Deserialize;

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
    segments: Vec<Segment>,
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

fn parse_roman(text: &str) -> Option<u64> {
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

impl Segment {
    fn label(&self, page: usize) -> String {
        let number = (self.start_number + (page - self.start_page) as u64).max(1);
        let numbering = match self.style {
            None => String::new(),
            Some(Style::Decimal) => number.to_string(),
            Some(Style::UpperRoman) => roman(number, true),
            Some(Style::LowerRoman) => roman(number, false),
            Some(style @ (Style::UpperLetters | Style::LowerLetters)) => {
                let base = if style == Style::UpperLetters {
                    b'A'
                } else {
                    b'a'
                };
                let letter = char::from(base + ((number - 1) % 26) as u8);
                // A label millions of letters long is never built.
                let repeat = ((number - 1) / 26 + 1).min(DISPLAY_CHARS as u64 + 1);
                letter.to_string().repeat(repeat as usize)
            }
        };
        format!("{}{numbering}", self.prefix)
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
        let mut starts: Vec<(usize, Option<Style>, String, u64)> = Vec::new();
        for range in ranges {
            let start = range.page_index.saturating_add(1) as usize;
            if start < 1 || start > total {
                continue;
            }
            let style = match range.style.as_deref() {
                None => None,
                Some("R") => Some(Style::UpperRoman),
                Some("r") => Some(Style::LowerRoman),
                Some("A") => Some(Style::UpperLetters),
                Some("a") => Some(Style::LowerLetters),
                Some(_) => Some(Style::Decimal),
            };
            let entry = (
                start,
                style,
                range.prefix.clone().unwrap_or_default(),
                range.start.filter(|start| *start >= 1).unwrap_or(1),
            );
            starts.retain(|existing| existing.0 != start);
            starts.push(entry);
        }
        if total > 0 && !starts.iter().any(|entry| entry.0 == 1) {
            starts.push((1, Some(Style::Decimal), String::new(), 1));
        }
        starts.sort_by_key(|entry| entry.0);
        let mut canonical: Vec<(usize, Option<Style>, String, u64)> = Vec::new();
        for entry in starts {
            if let Some(previous) = canonical.last()
                && previous.1 == entry.1
                && previous.2 == entry.2
                && (entry.1.is_none() || previous.3 + (entry.0 - previous.0) as u64 == entry.3)
            {
                continue;
            }
            canonical.push(entry);
        }
        let segments = canonical
            .iter()
            .enumerate()
            .map(|(index, (start, style, prefix, number))| Segment {
                start_page: *start,
                end_page: canonical.get(index + 1).map_or(total, |next| next.0 - 1),
                style: *style,
                prefix: prefix.clone(),
                start_number: *number,
            })
            .collect::<Vec<_>>();
        let implicit = matches!(segments.as_slice(), [only]
            if only.style == Some(Style::Decimal) && only.prefix.is_empty() && only.start_number == 1);
        Self {
            segments: if implicit { Vec::new() } else { segments },
        }
    }

    /// The labels differ from the ordinals.
    pub fn present(&self) -> bool {
        !self.segments.is_empty()
    }

    fn segment(&self, page: usize) -> Option<&Segment> {
        let index = self
            .segments
            .partition_point(|segment| segment.start_page <= page);
        self.segments
            .get(index.checked_sub(1)?)
            .filter(|segment| page <= segment.end_page)
    }

    /// The printed label of `page`, shortened for display.
    pub fn label(&self, page: usize) -> Option<String> {
        let label = self.segment(page)?.label(page);
        let label = label.trim();
        if label.is_empty() {
            return None;
        }
        Some(if label.chars().count() > DISPLAY_CHARS {
            format!("{}…", label.chars().take(DISPLAY_CHARS).collect::<String>())
        } else {
            label.to_owned()
        })
    }

    fn find_in_segments(&self, input: &str, folded: bool) -> Option<usize> {
        let fold = |text: &str| {
            if folded {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        let candidate = fold(input);
        for segment in &self.segments {
            if segment.style.is_none() {
                if fold(&segment.prefix) == candidate {
                    return Some(segment.start_page);
                }
                continue;
            }
            let Some(head) = input.get(..segment.prefix.len()) else {
                continue;
            };
            if fold(head) != fold(&segment.prefix) {
                continue;
            }
            let suffix = &input[segment.prefix.len()..];
            let Some(number) = segment.parse(&fold(suffix)) else {
                continue;
            };
            let Some(page) = (segment.start_page as u64 + number)
                .checked_sub(segment.start_number)
                .map(|page| page as usize)
            else {
                continue;
            };
            if (segment.start_page..=segment.end_page).contains(&page)
                && fold(&segment.label(page)) == candidate
            {
                return Some(page);
            }
        }
        None
    }

    /// The page an input names: an exact printed label, then the same
    /// ignoring case, then an ordinal within 1..=total
    /// (`findPageByPageLabelInput`).
    pub fn find(&self, input: &str, total: usize) -> Option<usize> {
        let input = input.trim();
        if input.is_empty() {
            return None;
        }
        self.find_in_segments(input, false)
            .or_else(|| self.find_in_segments(input, true))
            .or_else(|| {
                input
                    .bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| input.parse::<usize>().ok())
                    .flatten()
                    .filter(|page| (1..=total).contains(page))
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
