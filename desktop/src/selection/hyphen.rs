//! Resolve only actual line endings, never literal hyphens inside a line.
//! Keep byte positions until the copied selection or exported paragraph is complete.
use std::{borrow::Cow, collections::HashMap};
use unicode_script::UnicodeScript;

pub(crate) fn ends_word(text: &str) -> bool {
    text.strip_suffix(['-', '‐', '\u{ad}'])
        .is_some_and(|stem| stem.ends_with(char::is_alphanumeric))
}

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
    if first.is_uppercase() || word.contains('‐') {
        let mut key: String = first.to_lowercase().collect();
        key.extend(chars.map(|c| if c == '‐' { '-' } else { c }));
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
        } else {
            self.0.push(left.len());
        }
        true
    }

    pub(crate) fn finish(mut self, text: &mut String) {
        // A size-limited copy can have rolled back its last page.
        self.0.retain(|&end| end < text.len());
        if self.0.is_empty() {
            return;
        }
        let mut variants = HashMap::new();
        let mut candidates = Vec::new();
        for &end in &self.0 {
            let stem = text[..end].trim_end_matches(['-', '‐']);
            let (a, b) = parts(stem, &text[end..]);
            if a.contains(char::is_numeric) || b.contains(char::is_numeric) {
                continue;
            }
            let printed = &text[stem.len() - a.len()..end + b.len()];
            variants.entry(printed).or_insert_with(|| {
                let mut letters = a.chars().chain(b.chars());
                let script = letters.next().map(|c| c.script());
                let fallback = b.starts_with(char::is_lowercase)
                    && letters.all(|c| Some(c.script()) == script);
                let a = spelling(a);
                (format!("{a}{b}"), format!("{a}-{b}"), fallback)
            });
            candidates.push((stem.len(), printed));
        }
        if candidates.is_empty() {
            return;
        }
        let mut seen = HashMap::new();
        for (joined, kept, _) in variants.values() {
            seen.insert(joined.as_str(), false);
            seen.insert(kept.as_str(), false);
        }
        // Scan once, without indexing every word of a book. A broken word
        // cannot serve as evidence for its own spelling.
        let mut pending = self.0.into_iter().peekable();
        let mut end = 0;
        for piece in text.split_inclusive(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '‐'))
        {
            end += piece.len();
            let mut broken = false;
            while pending.next_if(|&at| at <= end).is_some() {
                broken = true;
            }
            let word = piece.trim_matches(|c: char| !c.is_alphanumeric());
            if !broken
                && !word.is_empty()
                && let Some(entry) = seen.get_mut(spelling(word).as_ref())
            {
                *entry = true;
            }
        }
        let mut remove = candidates
            .into_iter()
            .filter_map(|(at, printed)| {
                let (joined, kept, fallback) = &variants[printed];
                (seen[joined.as_str()] || (*fallback && !seen[kept.as_str()])).then_some(at)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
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
