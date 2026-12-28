//! Resolve only actual line endings, never literal hyphens inside a line.
//! Keep byte positions until the copied selection or exported paragraph is complete.
use std::{borrow::Cow, collections::HashMap};
use unicode_script::UnicodeScript;

pub(crate) fn ends_word(text: &str) -> bool {
    text.strip_suffix(['-', '‐', '\u{ad}'])
        .is_some_and(|stem| stem.ends_with(char::is_alphanumeric))
}

// Beyond either limit leave printed punctuation intact. The offset list costs
// at most 256 KiB on 64-bit hosts, independent of the clipboard byte ceiling.
const BREAK_LIMIT: usize = 32 * 1024;
const EVIDENCE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Breaks(Vec<usize>);

fn parts<'a, 'b>(left: &'a str, right: &'b str) -> (&'a str, &'b str) {
    let boundary = |c: char| !c.is_alphanumeric();
    (
        left.rsplit(boundary).next().unwrap_or_default(),
        right.split(boundary).next().unwrap_or_default(),
    )
}

// A capital at sentence start does not change a word's spelling.
fn spelling(word: &str) -> Cow<'_, str> {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return word.into();
    };
    if first.is_uppercase() {
        let mut key: String = first.to_lowercase().collect();
        key.push_str(chars.as_str());
        key.into()
    } else {
        word.into()
    }
}

impl Breaks {
    /// Return true when the next line continues the last token (also for a
    /// retained hyphen). The caller has already checked paragraph boundaries.
    pub(crate) fn tight(&mut self, left: &mut String, right: &str) -> bool {
        if !ends_word(left) || !right.starts_with(char::is_alphanumeric) {
            return false;
        }
        if let Some(stem) = left.strip_suffix('\u{ad}') {
            let (a, b) = parts(stem, right);
            if a.contains(char::is_numeric) || b.contains(char::is_numeric) {
                return false;
            }
            left.pop();
        } else if self.0.len() < BREAK_LIMIT {
            self.0.push(left.len());
        }
        true
    }

    pub(crate) fn finish(mut self, text: &mut String) {
        if self.0.len() == BREAK_LIMIT || text.len() > EVIDENCE_BYTES {
            return;
        }
        // A size-limited copy can have rolled back its last page.
        self.0.retain(|&end| end < text.len());
        if self.0.is_empty() {
            return;
        }
        let source = text.as_str();
        let candidate = |end: usize| {
            let stem = source[..end].trim_end_matches(['-', '‐']);
            let (a, b) = parts(stem, &source[end..]);
            let printed = &source[stem.len() - a.len()..end + b.len()];
            (stem.len(), printed, a, b)
        };
        let mut variants = HashMap::new();
        for &end in &self.0 {
            let (_, printed, a, b) = candidate(end);
            if a.contains(char::is_numeric) || b.contains(char::is_numeric) {
                continue;
            }
            variants.entry(printed).or_insert_with(|| {
                let mut letters = a.chars().chain(b.chars());
                let script = letters.next().map(|c| c.script());
                let fallback = b.starts_with(char::is_lowercase)
                    && letters.all(|c| Some(c.script()) == script);
                let a = spelling(a);
                (format!("{a}{b}"), format!("{a}-{}", spelling(b)), fallback)
            });
        }
        if variants.is_empty() {
            return;
        }
        let mut seen = HashMap::new();
        for (joined, kept, _) in variants.values() {
            seen.insert(joined.as_str(), false);
            seen.insert(kept.as_str(), false);
        }
        // Scan once, without indexing every word of a book. A broken word
        // cannot serve as evidence for its own spelling.
        let mut pending = self.0.iter().copied().peekable();
        let mut end = 0;
        for piece in text.split_inclusive(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '‐'))
        {
            end += piece.len();
            let mut broken = false;
            while pending.next_if(|&at| at <= end).is_some() {
                broken = true;
            }
            let word = piece.trim_matches(|c: char| !c.is_alphanumeric());
            if broken || word.is_empty() {
                continue;
            }
            // Match each adjacent pair in an intact compound, including its
            // inner seams (e.g. à-vis in vis-à-vis).
            let mut segments = word.split(['-', '‐']);
            let mut left = segments.next().unwrap_or_default();
            if left == word
                && let Some(entry) = seen.get_mut(spelling(word).as_ref())
            {
                *entry = true;
            }
            for right in segments {
                let pair = format!("{}-{}", spelling(left), spelling(right));
                if let Some(entry) = seen.get_mut(pair.as_str()) {
                    *entry = true;
                }
                left = right;
            }
        }
        self.0.retain_mut(|end| {
            let (at, printed, _, _) = candidate(*end);
            *end = at;
            variants
                .get(printed)
                .is_some_and(|(joined, kept, fallback)| {
                    seen[joined.as_str()] || (*fallback && !seen[kept.as_str()])
                })
        });
        let mut remove = self.0.into_iter().peekable();
        if remove.peek().is_some() {
            let mut offset = 0;
            text.retain(|c| {
                let keep = remove.next_if_eq(&offset).is_none();
                offset += c.len_utf8();
                keep
            });
        }
    }
}

#[test]
fn evidence_limits_retain_printed_hyphens() {
    let repeated = "a-\nb ".repeat(BREAK_LIMIT);
    assert_eq!(
        super::copy::collapse_paragraphs(&repeated),
        "a-b ".repeat(BREAK_LIMIT).trim_end()
    );
    let large = format!("exam-\nple {}", "x".repeat(EVIDENCE_BYTES));
    assert!(super::copy::collapse_paragraphs(&large).starts_with("exam-ple "));
}
