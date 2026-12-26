//! One result window projected onto the text the reader actually placed.
//! OCR decoding can give the index different separators or extra text.
//! A connected search rematches drifted pages on its existing engine worker.
use super::{Event, Hit, PageText, Query, Search, Window, Work, text::space as is_space};
use futures::channel::mpsc::UnboundedSender;
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use regex::{Regex, RegexBuilder};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    sync::OnceLock,
};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Match once per placed page, shared by painting, scrolling and the current
/// result rectangle. A new results window gets a fresh projection.
#[derive(Default)]
pub(crate) struct Visuals {
    pages: RefCell<HashMap<u32, Ranges>>,
    worker: Option<(mpsc::Sender<Work>, UnboundedSender<Event>)>,
    window: u64,
    pending: Cell<Option<u32>>,
    stop: Arc<AtomicBool>,
    pattern: OnceCell<Option<Regex>>,
}

pub(super) type Ranges = HashMap<usize, (usize, usize)>;

impl Visuals {
    pub(crate) fn connected(search: &Search) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            worker: Some((search.requests.clone(), search.events.clone())),
            window: NEXT.fetch_add(1, Ordering::Relaxed),
            pages: Default::default(),
            pattern: Default::default(),
            pending: Default::default(),
            stop: Default::default(),
        }
    }

    pub fn waiting(&self, page: u32) -> bool {
        self.pending.get().is_some() && !self.pages.borrow().contains_key(&page)
    }

    pub fn receive(&self, window: u64, page: u32, ranges: Ranges) {
        if self.window == window && self.pending.get() == Some(page) {
            self.pages.borrow_mut().insert(page, ranges);
            self.pending.set(None);
        }
    }

    pub fn range(
        &self,
        text: &str,
        query: &Query,
        results: &[Hit],
        hit: &Hit,
    ) -> Option<(usize, usize)> {
        if let Some(ranges) = self.pages.borrow().get(&hit.page_number) {
            return ranges.get(&hit.page_match_index).copied();
        }
        if self.pending.get().is_some() {
            return None;
        }
        let start = results.partition_point(|other| other.page_number < hit.page_number);
        let end = results.partition_point(|other| other.page_number <= hit.page_number);
        let hits = &results[start..end];
        if hits.is_empty() {
            return None;
        }
        let units: Vec<_> = text.encode_utf16().collect();
        let ranges = if hits.iter().all(|hit| {
            let excerpt = &hit.excerpt;
            units
                .get(hit.start_offset..hit.end_offset)
                .is_some_and(|span| span.iter().copied().eq(excerpt.matched.encode_utf16()))
                && (self.worker.is_none() || {
                    // An inserted copy can have the same spelling at the old
                    // offset. Let the engine compare uncertain excerpts.
                    let left = excerpt.before.encode_utf16().collect::<Vec<_>>();
                    reads(
                        units[..hit.start_offset].iter().rev(),
                        left.into_iter().rev(),
                    ) && reads(units[hit.end_offset..].iter(), excerpt.after.encode_utf16())
                })
        }) {
            hits.iter()
                .map(|hit| (hit.page_match_index, (hit.start_offset, hit.end_offset)))
                .collect()
        } else if let Some((requests, events)) = &self.worker {
            let placed = Placement {
                window: self.window,
                text: PageText::Text {
                    text: text.to_owned(),
                    incomplete: false,
                },
                hits: hits.to_vec(),
                query: query.clone(),
            };
            if requests
                .send(Work {
                    placed: Some(placed),
                    request: None,
                    stop: self.stop.clone(),
                    events: events.clone(),
                })
                .is_ok()
            {
                self.pending.set(Some(hit.page_number));
                return None;
            }
            Ranges::new()
        } else {
            self.project(text, query, hits)
        };
        let result = ranges.get(&hit.page_match_index).copied();
        self.pages.borrow_mut().insert(hit.page_number, ranges);
        result
    }

    fn project(&self, text: &str, query: &Query, hits: &[Hit]) -> Ranges {
        let Some(pattern) = self.pattern.get_or_init(|| pattern(query)) else {
            return Ranges::new();
        };
        let first = hits[0].page_match_index;
        let normalized_query = normalize_search_fragment(&query.text);
        let folds = if query.use_regex {
            MarkScripts::NONE
        } else {
            search_mark_folds(&normalized_query)
        };
        let use_whole_word = query.whole_word
            && (query.use_regex || !contains_unsegmented_script(&normalized_query));
        let (folded, spans) = fold_with_utf16_spans(text, folds);
        pattern
            .find_iter(&folded)
            .filter(|m| !m.is_empty())
            .filter(|m| {
                !use_whole_word
                    || (!folded[..m.start()].chars().next_back().is_some_and(word)
                        && !folded[m.end()..].chars().next().is_some_and(word))
            })
            .enumerate()
            .skip(first)
            .take(hits.len())
            .filter_map(|(ordinal, m)| {
                let start = spans.get(m.start())?.0;
                let end = spans.get(m.end().checked_sub(1)?)?.1;
                Some((ordinal, (start, end)))
            })
            .collect()
    }
}

impl Drop for Visuals {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Placement {
    pub window: u64,
    pub text: PageText,
    pub hits: Vec<Hit>,
    pub query: Query,
}

impl Placement {
    pub fn ranges(&self, placed: &Window) -> Ranges {
        let mut ranges = Ranges::new();
        if placed.truncated {
            return ranges;
        }
        // All of the page's hits, and the placed text has as many: they are
        // the same occurrences in reading order, repeated lines included.
        if self
            .hits
            .first()
            .is_some_and(|hit| hit.page_match_index == 0)
            && self.hits.len() == placed.results.len()
        {
            return self
                .hits
                .iter()
                .zip(&placed.results)
                .map(|(old, new)| (old.page_match_index, (new.start_offset, new.end_offset)))
                .collect();
        }
        let mut claimed = HashMap::new();
        for old in &self.hits {
            // A new occurrence in the placed text can shift every ordinal.
            // Prefer a unique match with matching context on both sides, then
            // one side, breaking ties in favour of verbatim text over
            // whitespace-only separator drift. With no distinguishing context,
            // do not paint.
            let score = |new: &Hit| -> (usize, usize) {
                let whole_page = |hit: &Hit| {
                    let e = &hit.excerpt;
                    !e.prefix && !e.suffix && e.before.is_empty() && e.after.is_empty()
                };
                let (before_matched, before_exact) = excerpt_side_match(
                    &old.excerpt.before,
                    &new.excerpt.before,
                    old.excerpt.prefix,
                    new.excerpt.prefix,
                    true,
                );
                let (after_matched, after_exact) = excerpt_side_match(
                    &old.excerpt.after,
                    &new.excerpt.after,
                    old.excerpt.suffix,
                    new.excerpt.suffix,
                    false,
                );
                let whole = usize::from(whole_page(old) && whole_page(new));
                (
                    before_matched + after_matched + whole,
                    before_exact + after_exact + whole,
                )
            };
            let best = placed.results.iter().map(score).max().unwrap_or((0, 0));
            if best == (0, 0) {
                continue;
            }
            let mut matches = placed.results.iter().filter(|new| score(new) == best);
            if let Some(found) = matches.next()
                && matches.next().is_none()
            {
                let span = (found.start_offset, found.end_offset);
                ranges.insert(old.page_match_index, span);
                *claimed.entry(span).or_insert(0) += 1;
            }
        }
        ranges.retain(|_, span| claimed.get(span) == Some(&1));
        ranges
    }
}

/// Compares one excerpt side (left or right of a hit) between the indexed text
/// and the placed page text. Returns `(matched, exact)`: `(1, 1)` for a
/// verbatim match, `(1, 0)` when the non-whitespace characters match radiating
/// away from the hit (tolerating OCR separator drift such as `"No.7 "` vs
/// `"No. 7 "`), and `(0, 0)` otherwise.
fn excerpt_side_match(
    old: &str,
    new: &str,
    old_truncated: bool,
    new_truncated: bool,
    reverse: bool,
) -> (usize, usize) {
    if old.trim().is_empty() {
        return (0, 0);
    }
    if old == new {
        return (1, 1);
    }
    let matches_non_space = if reverse {
        non_space_matches(
            old.chars().rev().filter(|&ch| !is_space(ch)),
            new.chars().rev().filter(|&ch| !is_space(ch)),
            old_truncated,
            new_truncated,
        )
    } else {
        non_space_matches(
            old.chars().filter(|&ch| !is_space(ch)),
            new.chars().filter(|&ch| !is_space(ch)),
            old_truncated,
            new_truncated,
        )
    };
    if matches_non_space { (1, 0) } else { (0, 0) }
}

fn non_space_matches(
    mut left: impl Iterator<Item = char>,
    mut right: impl Iterator<Item = char>,
    left_truncated: bool,
    right_truncated: bool,
) -> bool {
    let mut compared = 0usize;
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b => compared += 1,
            (Some(_), Some(_)) => return false,
            (None, None) => return compared > 0,
            (None, Some(_)) => return left_truncated && compared > 0,
            (Some(_), None) => return right_truncated && compared > 0,
        }
    }
}

/// Whether the page's units, walked away from a match, spell this side of an
/// excerpt. The engine writes a whitespace run as one space and trims the
/// outer end, so a side with no text means only whitespace is left.
fn reads<'a>(units: impl Iterator<Item = &'a u16>, mut side: impl Iterator<Item = u16>) -> bool {
    let space = |unit: u16| char::from_u32(unit.into()).is_some_and(is_space);
    let mut after_space = false;
    let mut units = units
        .filter_map(|&unit| {
            let run = space(unit);
            let repeated = run && after_space;
            after_space = run;
            (!repeated).then_some(if run { u16::from(b' ') } else { unit })
        })
        .peekable();
    match side.next() {
        None => units.all(space),
        Some(first) => units.next() == Some(first) && side.all(|unit| units.next() == Some(unit)),
    }
}

fn pattern(query: &Query) -> Option<Regex> {
    let normalized = normalize_search_fragment(&query.text);
    let expression = if query.use_regex {
        normalized
    } else {
        Regex::new(r"\s+")
            .unwrap()
            .split(&normalized)
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(r"\s+")
    };
    RegexBuilder::new(&expression)
        .case_insensitive(!query.match_case)
        .build()
        .ok()
}

/// Same presentation-ligature, long-s, and apostrophe folds as `native/pdf-search`.
fn fold_search_ligature(character: char) -> Option<&'static str> {
    match character {
        '\u{fb00}' => Some("ff"),
        '\u{fb01}' => Some("fi"),
        '\u{fb02}' => Some("fl"),
        '\u{fb03}' => Some("ffi"),
        '\u{fb04}' => Some("ffl"),
        '\u{fb05}' | '\u{fb06}' => Some("st"),
        '\u{17f}' => Some("s"),
        '\u{2019}' => Some("'"),
        _ => None,
    }
}

/// Scripts whose vowel points, cantillation, harakat, or accents literal search
/// may fold away, mirroring `native/pdf-search`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MarkScripts(u8);

impl MarkScripts {
    const NONE: Self = Self(0);
    const HEBREW: Self = Self(1);
    const ARABIC: Self = Self(2);
    const SYRIAC: Self = Self(4);
    const GREEK: Self = Self(8);
    const ALL: Self = Self(15);

    fn contains(self, script: Self) -> bool {
        self.0 & script.0 != 0
    }
}

fn is_combining_mark(character: char) -> bool {
    character.general_category_group() == GeneralCategoryGroup::Mark
}

/// Matches `native/pdf-search::is_greek_letter`: spacing accents such as `῍`
/// are symbols, so their marks never fold.
fn is_greek_letter(character: char) -> bool {
    matches!(
        character,
        '\u{370}'..='\u{373}'
            | '\u{375}'..='\u{377}'
            | '\u{37a}'..='\u{37d}'
            | '\u{37f}'
            | '\u{384}'
            | '\u{386}'
            | '\u{388}'..='\u{38a}'
            | '\u{38c}'
            | '\u{38e}'..='\u{3a1}'
            | '\u{3a3}'..='\u{3e1}'
            | '\u{3f0}'..='\u{3ff}'
            | '\u{1d26}'..='\u{1d2a}'
            | '\u{1d5d}'..='\u{1d61}'
            | '\u{1d66}'..='\u{1d6a}'
            | '\u{1dbf}'
            | '\u{1f00}'..='\u{1ffe}'
            | '\u{2126}'
            | '\u{ab65}'
            | '\u{10140}'..='\u{1018e}'
            | '\u{101a0}'
            | '\u{1d200}'..='\u{1d245}'
    ) && character.is_alphabetic()
}

/// Matches `native/pdf-search::search_mark_script`.
fn search_mark_script(mark: char, base: Option<char>) -> Option<MarkScripts> {
    match mark {
        '\u{591}'..='\u{5bd}'
        | '\u{5bf}'
        | '\u{5c1}'
        | '\u{5c2}'
        | '\u{5c4}'
        | '\u{5c5}'
        | '\u{5c7}' => Some(MarkScripts::HEBREW),
        '\u{64b}'..='\u{65f}' | '\u{670}' => Some(MarkScripts::ARABIC),
        '\u{730}'..='\u{74a}' => Some(MarkScripts::SYRIAC),
        _ if base.is_some_and(is_greek_letter) => Some(MarkScripts::GREEK),
        _ => None,
    }
}

/// Scripts a literal query folds: those it writes no marks in.
fn search_mark_folds(query: &str) -> MarkScripts {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let mut base = None;
    let mut folds = MarkScripts::ALL.0;
    for character in nfd.normalize_iter(query.chars()) {
        if !is_combining_mark(character) {
            base = Some(character);
        } else if let Some(script) = search_mark_script(character, base) {
            folds &= !script.0;
        }
    }
    MarkScripts(folds)
}

/// Canonical composition plus the presentation ligatures and long-s folds of
/// `native/pdf-search`.
fn normalize_search_fragment(value: &str) -> String {
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut folded = String::with_capacity(value.len());
    for ch in value.chars() {
        match fold_search_ligature(ch) {
            Some(rep) => folded.push_str(rep),
            None => folded.push(ch),
        }
    }
    nfc.normalize(&folded).into_owned()
}

/// Byte length of the search cluster at the start of `text`, matching
/// `native/pdf-search::search_cluster_len`.
fn search_cluster_len(text: &str) -> usize {
    fn skip_one(text: &str, range: std::ops::RangeInclusive<char>) -> Option<&str> {
        let mut characters = text.chars();
        characters
            .next()
            .filter(|character| range.contains(character))
            .map(|_| characters.as_str())
    }
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return 0;
    };
    let mut rest = characters.as_str();
    if ('\u{1100}'..='\u{1112}').contains(&first) {
        if let Some(after_vowel) = skip_one(rest, '\u{1161}'..='\u{1175}') {
            rest = skip_one(after_vowel, '\u{11a8}'..='\u{11c2}').unwrap_or(after_vowel);
        }
    } else if ('\u{ac00}'..='\u{d7a3}').contains(&first) {
        rest = skip_one(rest, '\u{11a8}'..='\u{11c2}').unwrap_or(rest);
    }
    text.len() - rest.trim_start_matches(is_combining_mark).len()
}

/// Folds `value` with the same ligature, script-mark, and NFC rules as
/// `native/pdf-search`, mapping each output byte back to its original cluster's
/// `(start_utf16, end_utf16)` span.
fn fold_with_utf16_spans(value: &str, folds: MarkScripts) -> (String, Vec<(usize, usize)>) {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut folded = String::with_capacity(value.len());
    let mut spans = Vec::with_capacity(value.len());
    let mut scratch = String::new();
    let mut rest = value;
    let mut utf16 = 0usize;
    while !rest.is_empty() {
        let cluster_len = search_cluster_len(rest);
        let cluster = &rest[..cluster_len];
        rest = &rest[cluster_len..];
        let len_u16 = cluster.encode_utf16().count();
        let span = (utf16, utf16 + len_u16);
        utf16 += len_u16;

        scratch.clear();
        for ch in cluster.chars() {
            match fold_search_ligature(ch) {
                Some(rep) => scratch.push_str(rep),
                None => scratch.push(ch),
            }
        }
        let start = folded.len();
        if folds == MarkScripts::NONE {
            folded.extend(nfc.normalize_iter(scratch.chars()));
        } else {
            let mut base = None;
            let filtered = nfd.normalize_iter(scratch.chars()).filter(|&ch| {
                if !is_combining_mark(ch) {
                    base = Some(ch);
                    return true;
                }
                !(base.is_some()
                    && search_mark_script(ch, base).is_some_and(|script| folds.contains(script)))
            });
            folded.extend(nfc.normalize_iter(filtered));
        }
        for _ in start..folded.len() {
            spans.push(span);
        }
    }
    (folded, spans)
}

/// Matches `native/pdf-search::contains_unsegmented_script`: CJK literal
/// whole-word queries do not impose Latin-style adjacent-letter boundaries.
pub(crate) fn contains_unsegmented_script(value: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").ok())
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(value))
}

// The engine's WORD_CHARACTER_CLASS.
pub(crate) fn word(c: char) -> bool {
    matches!(c, '_' | '\'' | '’')
        || matches!(
            c.general_category_group(),
            GeneralCategoryGroup::Letter
                | GeneralCategoryGroup::Number
                | GeneralCategoryGroup::Mark
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Excerpt;

    fn hit(start: usize, end: usize, matched: &str) -> Hit {
        Hit {
            page_number: 1,
            page_match_index: 0,
            match_index: 0,
            start_offset: start,
            end_offset: end,
            excerpt: Excerpt {
                prefix: false,
                suffix: false,
                before: String::new(),
                matched: matched.into(),
                after: String::new(),
            },
        }
    }

    #[test]
    #[ignore = "needs evb-engine via EVB_ENGINE_PATH or next to the test binary"]
    fn shifted_pointed_hits_keep_the_range_matched_by_the_engine() {
        use crate::search::{Index, Scratch, Source, Worker};

        let engine = std::env::var_os("EVB_ENGINE_PATH")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| crate::engine::engine_path().unwrap());
        let scratch = Scratch::create().unwrap();
        let index = Index {
            source: Source::Pdf {
                path: scratch.path().join("unused.pdf"),
                pages: 1,
            },
            revision: "placed-test".into(),
            scratch,
            engine,
            next_output: std::sync::atomic::AtomicU64::new(0),
        };
        for (query, spelling) in [
            ("שלום", "שָׁלוֹם"),
            ("كتاب", "كِتَاب"),
            ("ܫܠܡܐ", "ܫܠܵܡܵܐ"),
            ("λογος", "λόγος"),
            ("office", "oﬃce"),
        ] {
            let query = Query {
                text: query.into(),
                ..Query::default()
            };
            let n = spelling.encode_utf16().count();
            let mut found = hit(10, 10 + n, spelling);
            found.excerpt.after = " end".into();
            let displayed = format!("x {spelling} end");
            let (out, inbox) = mpsc::channel();
            let (search, _) = Search::attach(out);
            let visuals = Visuals::connected(&search);
            let range = || visuals.range(&displayed, &query, std::slice::from_ref(&found), &found);
            assert_eq!(range(), None);
            let work = inbox.try_recv().unwrap();
            let placed = work.placed.as_ref().unwrap();
            let worker = Worker {
                index: &index,
                work: &work,
            };
            visuals.receive(placed.window, 1, worker.place(placed).unwrap());
            assert_eq!(range(), Some((2, 2 + n)), "{displayed}");
        }
    }

    /// Three equal lines: excerpts hold a space where the page text holds a
    /// line break, and the last hit's context repeats an earlier one's.
    fn repeated_lines() -> (String, Vec<Hit>) {
        let text = ["a needle b needle"; 3].join("\n");
        let flat = text.replace('\n', " ");
        let hits = flat
            .match_indices("needle")
            .enumerate()
            .map(|(ordinal, (start, matched))| {
                let mut found = hit(start, start + 6, matched);
                found.page_match_index = ordinal;
                // A short context, so that lines repeat it exactly.
                found.excerpt.before = flat[start.saturating_sub(11)..start].trim_start().into();
                let end = (start + 6 + 11).min(flat.len());
                found.excerpt.after = flat[start + 6..end].trim_end().into();
                found
            })
            .collect();
        (text, hits)
    }

    #[test]
    fn every_hit_of_unchanged_text_across_line_breaks_is_placed_at_once() {
        let (text, hits) = repeated_lines();
        let query = Query {
            text: "needle".into(),
            ..Query::default()
        };
        let (out, inbox) = mpsc::channel();
        let (search, _) = Search::attach(out);
        let visuals = Visuals::connected(&search);
        for found in &hits {
            assert_eq!(
                visuals.range(&text, &query, &hits, found),
                Some((found.start_offset, found.end_offset))
            );
        }
        assert!(inbox.try_recv().is_err());
    }

    #[test]
    fn every_hit_of_a_drifted_page_of_repeated_lines_is_placed() {
        let (_, hits) = repeated_lines();
        let mut placed = Window {
            results: hits.clone(),
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        for new in &mut placed.results {
            new.start_offset += 2;
            new.end_offset += 2;
        }
        let request = Placement {
            window: 1,
            text: PageText::Unavailable,
            hits: hits.clone(),
            query: Query::default(),
        };
        let ranges = request.ranges(&placed);
        for old in &hits {
            assert_eq!(
                ranges.get(&old.page_match_index),
                Some(&(old.start_offset + 2, old.end_offset + 2))
            );
        }
    }

    #[test]
    fn aligned_ink_is_immediate_but_an_inserted_copy_at_the_old_offset_is_not() {
        let mut found = hit(0, 1, "x");
        found.excerpt.after = " blue".into();
        let query = Query {
            text: "x".into(),
            ..Query::default()
        };
        for (text, expected) in [("x blue", Some((0, 1))), ("x red x blue", None)] {
            let (out, inbox) = mpsc::channel();
            let (search, _) = Search::attach(out);
            let visuals = Visuals::connected(&search);
            assert_eq!(
                visuals.range(text, &query, std::slice::from_ref(&found), &found),
                expected
            );
            assert_eq!(inbox.try_recv().is_ok(), expected.is_none());
        }
    }

    #[test]
    fn an_inserted_occurrence_is_not_selected_by_ordinal() {
        let mut old = hit(16, 17, "x");
        old.excerpt.after = " blue".into();
        let request = Placement {
            window: 4,
            text: PageText::Text {
                text: "x red x blue".into(),
                incomplete: false,
            },
            hits: vec![old],
            query: Query {
                text: "x".into(),
                ..Query::default()
            },
        };
        let mut green = hit(6, 7, "x");
        green.excerpt.after = " blue".into();
        let mut matches = Window {
            results: vec![hit(0, 1, "x"), green.clone()],
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        assert_eq!(request.ranges(&matches).get(&0), Some(&(6, 7)));
        matches.results[0].excerpt.after = green.excerpt.after;
        assert!(request.ranges(&matches).is_empty());
    }

    #[test]
    fn visual_fallback_matches_ligatures_and_unsegmented_whole_word_hits() {
        // R06.1: indexed text had three extra leading characters ("XXXoﬃce 日本語 end"),
        // while the displayed page text projects to "oﬃce 日本語 end" (UTF-16 offsets shifted by -3).
        let displayed = "o\u{fb03}ce \u{65e5}\u{672c}\u{8a9e} end";

        let ligature_query = Query {
            text: "office".into(),
            match_case: false,
            whole_word: false,
            use_regex: false,
        };
        let ligature_hit = hit(3, 7, "o\u{fb03}ce");
        assert_eq!(
            Visuals::default().range(
                displayed,
                &ligature_query,
                std::slice::from_ref(&ligature_hit),
                &ligature_hit
            ),
            Some((0, 4))
        );

        let cjk_query = Query {
            text: "\u{65e5}\u{672c}".into(),
            match_case: false,
            whole_word: true,
            use_regex: false,
        };
        let cjk_hit = hit(8, 10, "\u{65e5}\u{672c}");
        assert_eq!(
            Visuals::default().range(
                displayed,
                &cjk_query,
                std::slice::from_ref(&cjk_hit),
                &cjk_hit
            ),
            Some((5, 7))
        );
    }

    #[test]
    fn visual_fallback_matches_pointed_and_accented_scripts_without_shifting_hits() {
        // R20.1: index text had "No.7 ἄλφα αλφα", placed page text has "No. 7 ἄλφα αλφα".
        // Unaccented literal query "αλφα" must highlight both hits on their own words
        // instead of skipping "ἄλφα" and landing Hit 0 on the second word.
        let displayed = "No. 7 \u{1f04}\u{3bb}\u{3c6}\u{3b1} \u{3b1}\u{3bb}\u{3c6}\u{3b1}";
        let query = Query {
            text: "\u{3b1}\u{3bb}\u{3c6}\u{3b1}".into(),
            ..Query::default()
        };
        let mut hit0 = hit(5, 9, "\u{1f04}\u{3bb}\u{3c6}\u{3b1}");
        hit0.page_match_index = 0;
        let mut hit1 = hit(10, 14, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        hit1.page_match_index = 1;
        let hits = [hit0, hit1];
        let visuals = Visuals::default();
        assert_eq!(
            visuals.range(displayed, &query, &hits, &hits[0]),
            Some((6, 10))
        );
        assert_eq!(
            visuals.range(displayed, &query, &hits, &hits[1]),
            Some((11, 15))
        );

        // Writing an accent in the query keeps Greek marks faithful (only Hit 0 matches).
        let accented_query = Query {
            text: "\u{1f04}\u{3bb}\u{3c6}\u{3b1}".into(),
            ..Query::default()
        };
        let accented_hits = [hit(5, 9, "\u{1f04}\u{3bb}\u{3c6}\u{3b1}")];
        assert_eq!(
            Visuals::default().range(
                displayed,
                &accented_query,
                &accented_hits,
                &accented_hits[0]
            ),
            Some((6, 10))
        );

        // Decomposed polytonic Greek clusters map back to the full combining cluster.
        let decomposed =
            "No. 7 \u{3b1}\u{313}\u{301}\u{3bb}\u{3c6}\u{3b1} \u{3b1}\u{3bb}\u{3c6}\u{3b1}";
        let visuals_decomposed = Visuals::default();
        assert_eq!(
            visuals_decomposed.range(decomposed, &query, &hits, &hits[0]),
            Some((6, 12))
        );
        assert_eq!(
            visuals_decomposed.range(decomposed, &query, &hits, &hits[1]),
            Some((13, 17))
        );
        assert_eq!(
            Visuals::default().range(
                decomposed,
                &accented_query,
                &accented_hits,
                &accented_hits[0]
            ),
            Some((6, 12))
        );

        // Hebrew, Arabic (including hamza decomposition), and Syriac mark folding.
        for (q, spelling) in [
            ("שלום", "שָׁלוֹם"),
            ("كتاب", "كِتَاب"),
            ("احمد", "أَحْمَد"),
            ("ܫܠܡܐ", "ܫܠܵܡܵܐ"),
        ] {
            let q = Query {
                text: q.into(),
                ..Query::default()
            };
            let len = spelling.encode_utf16().count();
            let found = hit(10, 10 + len, spelling);
            let page = format!("x {spelling} end");
            assert_eq!(
                Visuals::default().range(&page, &q, std::slice::from_ref(&found), &found),
                Some((2, 2 + len)),
                "{page}"
            );
        }

        // Latin accents do not fold, while canonical NFC/NFD composition still matches.
        let latin_unaccented = Query {
            text: "cafe".into(),
            ..Query::default()
        };
        let latin_hit = hit(10, 14, "caf\u{e9}");
        assert_eq!(
            Visuals::default().range(
                "x caf\u{e9} end",
                &latin_unaccented,
                std::slice::from_ref(&latin_hit),
                &latin_hit
            ),
            None
        );
        let latin_accented = Query {
            text: "caf\u{e9}".into(),
            ..Query::default()
        };
        assert_eq!(
            Visuals::default().range(
                "x cafe\u{301} end",
                &latin_accented,
                std::slice::from_ref(&latin_hit),
                &latin_hit
            ),
            Some((2, 7))
        );

        // Spacing Greek accent symbols (e.g. `῍`, U+1FCD = U+1FBF + U+0300) do not fold.
        let spacing_query = Query {
            text: "\u{1fbf}".into(),
            ..Query::default()
        };
        let spacing_hit = hit(10, 11, "\u{1fcd}");
        assert_eq!(
            Visuals::default().range(
                "x \u{1fcd} end",
                &spacing_query,
                std::slice::from_ref(&spacing_hit),
                &spacing_hit
            ),
            None
        );
    }

    #[test]
    fn split_window_placement_tolerates_separator_drift_without_guessing_ambiguous_hits() {
        // Mid-page 500-hit window boundary carrying only Hit 1, while OCR inserted a space in "No. 7".
        let mut old1 = hit(10, 14, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        old1.page_match_index = 1;
        old1.excerpt.before = "No.7 \u{1f04}\u{3bb}\u{3c6}\u{3b1} ".into();

        let mut placed0 = hit(6, 10, "\u{1f04}\u{3bb}\u{3c6}\u{3b1}");
        placed0.page_match_index = 0;
        placed0.excerpt.before = "No. 7 ".into();
        placed0.excerpt.after = " \u{3b1}\u{3bb}\u{3c6}\u{3b1}".into();

        let mut placed1 = hit(11, 15, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        placed1.page_match_index = 1;
        placed1.excerpt.before = "No. 7 \u{1f04}\u{3bb}\u{3c6}\u{3b1} ".into();

        let request = Placement {
            window: 9,
            text: PageText::Unavailable,
            hits: vec![old1],
            query: Query {
                text: "\u{3b1}\u{3bb}\u{3c6}\u{3b1}".into(),
                ..Query::default()
            },
        };
        let placed = Window {
            results: vec![placed0.clone(), placed1.clone()],
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        assert_eq!(request.ranges(&placed).get(&1), Some(&(11, 15)));

        // Truncated excerpt window where one inserted space pushed one leading char off the left edge.
        let mut trunc_old = hit(80, 84, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        trunc_old.page_match_index = 1;
        trunc_old.excerpt.prefix = true;
        trunc_old.excerpt.before = "abcdef No.7 \u{1f04}\u{3bb}\u{3c6}\u{3b1} ".into();

        let mut trunc_new = hit(81, 85, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        trunc_new.page_match_index = 1;
        trunc_new.excerpt.prefix = true;
        trunc_new.excerpt.before = "bcdef No. 7 \u{1f04}\u{3bb}\u{3c6}\u{3b1} ".into();

        let trunc_req = Placement {
            window: 10,
            text: PageText::Unavailable,
            hits: vec![trunc_old],
            query: request.query.clone(),
        };
        let trunc_placed = Window {
            results: vec![placed0, trunc_new],
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        assert_eq!(trunc_req.ranges(&trunc_placed).get(&1), Some(&(81, 85)));

        // An untruncated start-of-page hit ("7 ") must not match a truncated mid-page hit.
        let mut page_start_new = hit(2, 6, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        page_start_new.page_match_index = 0;
        page_start_new.excerpt.before = "7 ".into();
        let mut mid_page_old = hit(80, 84, "\u{3b1}\u{3bb}\u{3c6}\u{3b1}");
        mid_page_old.page_match_index = 1;
        mid_page_old.excerpt.prefix = true;
        mid_page_old.excerpt.before = "No.7 ".into();
        let mismatch_req = Placement {
            window: 11,
            text: PageText::Unavailable,
            hits: vec![mid_page_old],
            query: request.query.clone(),
        };
        let mismatch_placed = Window {
            results: vec![page_start_new],
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        assert!(mismatch_req.ranges(&mismatch_placed).is_empty());

        // Ambiguous space-drifted hits still refuse to guess.
        let mut dup = placed1.clone();
        dup.start_offset = 21;
        dup.end_offset = 25;
        let ambiguous = Window {
            results: vec![placed1, dup],
            truncated: false,
            page_count: 1,
            coverage: None,
        };
        assert!(request.ranges(&ambiguous).is_empty());
    }
}
