//! One result window projected onto the text the reader actually placed.
//! OCR decoding can give the index different separators or extra text.
//! A connected search rematches drifted pages on its existing engine worker.
use super::{Event, Hit, PageText, Query, Search, Window, Work, text, text::space as is_space};
use futures::channel::mpsc::UnboundedSender;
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
        let ranges = if hits
            .iter()
            .all(|hit| exact_hit(&units, hit, self.worker.is_some()))
        {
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
        let use_whole_word = query.whole_word
            && (query.use_regex || !contains_unsegmented_script(&fold_literal(&query.text)));
        if !query.use_regex {
            let (folded, spans) = fold_with_utf16_spans(text);
            return pattern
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
                .collect();
        }
        let mut byte = 0;
        let mut utf16 = 0;
        pattern
            .find_iter(text)
            .filter(|m| !m.is_empty())
            .filter(|m| {
                !use_whole_word
                    || (!text[..m.start()].chars().next_back().is_some_and(word)
                        && !text[m.end()..].chars().next().is_some_and(word))
            })
            .enumerate()
            .skip(first)
            .take(hits.len())
            .map(|(ordinal, m)| {
                let start = utf16 + text[byte..m.start()].encode_utf16().count();
                utf16 = start + m.as_str().encode_utf16().count();
                byte = m.end();
                (ordinal, (start, utf16))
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
            // Prefer a unique match with unchanged text on both sides, then
            // one side. With no distinguishing context, do not paint.
            let score = |new: &Hit| {
                let whole_page = |hit: &Hit| {
                    let e = &hit.excerpt;
                    !e.prefix && !e.suffix && e.before.is_empty() && e.after.is_empty()
                };
                usize::from(
                    !old.excerpt.before.trim().is_empty()
                        && old.excerpt.before == new.excerpt.before,
                ) + usize::from(
                    !old.excerpt.after.trim().is_empty() && old.excerpt.after == new.excerpt.after,
                ) + usize::from(whole_page(old) && whole_page(new))
            };
            let best = placed.results.iter().map(score).max().unwrap_or(0);
            if best == 0 {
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

/// The indexed span must still identify this occurrence on the displayed text layer.
pub(crate) fn exact_hit(units: &[u16], hit: &Hit, check_context: bool) -> bool {
    let excerpt = &hit.excerpt;
    units
        .get(hit.start_offset..hit.end_offset)
        .is_some_and(|span| span.iter().copied().eq(excerpt.matched.encode_utf16()))
        && (!check_context || {
            let left = excerpt.before.encode_utf16().collect::<Vec<_>>();
            reads(
                units[..hit.start_offset].iter().rev(),
                left.into_iter().rev(),
            ) && reads(units[hit.end_offset..].iter(), excerpt.after.encode_utf16())
        })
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
    let expression = if query.use_regex {
        query.text.clone()
    } else {
        let folded = fold_literal(&query.text);
        Regex::new(r"\s+")
            .unwrap()
            .split(&folded)
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(r"\s+")
    };
    RegexBuilder::new(&expression)
        .case_insensitive(!query.match_case)
        .build()
        .ok()
}

/// Same presentation-ligature, long-s, apostrophe and broken-line folds as `native/pdf-search`.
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
        text::BROKEN_LINE => Some(""),
        _ => None,
    }
}

fn fold_literal(value: &str) -> String {
    let mut folded = String::with_capacity(value.len());
    for ch in value.chars() {
        match fold_search_ligature(ch) {
            Some(rep) => folded.push_str(rep),
            None => folded.push(ch),
        }
    }
    folded
}

/// Folds `value` with `fold_search_ligature` and maps each output byte to the
/// original character's `(start_utf16, end_utf16)` span.
fn fold_with_utf16_spans(value: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(value.len());
    let mut spans = Vec::with_capacity(value.len());
    let mut utf16 = 0usize;
    for ch in value.chars() {
        let len_u16 = ch.len_utf16();
        let span = (utf16, utf16 + len_u16);
        utf16 += len_u16;
        if let Some(rep) = fold_search_ligature(ch) {
            folded.push_str(rep);
            for _ in 0..rep.len() {
                spans.push(span);
            }
        } else {
            let start = folded.len();
            folded.push(ch);
            for _ in start..folded.len() {
                spans.push(span);
            }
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
        let path = scratch.path().join("unused.pdf");
        std::fs::write(&path, b"").unwrap();
        let index = Index {
            source: Source::Pdf {
                grant: crate::application::grant::Grant::acquire(path).unwrap(),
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
}
