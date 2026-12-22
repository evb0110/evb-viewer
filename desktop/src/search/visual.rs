//! One result window projected onto the text the reader actually placed.
//! OCR decoding can give the index different separators or extra text.
//! When offsets disagree, recover the requested occurrences by page ordinal.
use super::{Hit, Query};
use regex::{Regex, RegexBuilder};
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    sync::OnceLock,
};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Match once per placed page, shared by painting, scrolling and the current
/// result rectangle. A new results window gets a fresh projection.
#[derive(Default)]
pub(crate) struct Visuals {
    pages: RefCell<HashMap<u32, Ranges>>,
    pattern: OnceCell<Option<Regex>>,
}

type Ranges = HashMap<usize, (usize, usize)>;

impl Visuals {
    pub fn range(
        &self,
        text: &str,
        query: &Query,
        results: &[Hit],
        hit: &Hit,
    ) -> Option<(usize, usize)> {
        self.pages
            .borrow_mut()
            .entry(hit.page_number)
            .or_insert_with(|| {
                let start = results.partition_point(|other| other.page_number < hit.page_number);
                let end = results.partition_point(|other| other.page_number <= hit.page_number);
                self.project(text, query, &results[start..end])
            })
            .get(&hit.page_match_index)
            .copied()
    }

    fn project(&self, text: &str, query: &Query, hits: &[Hit]) -> Ranges {
        let units: Vec<_> = text.encode_utf16().collect();
        if hits.iter().all(|hit| {
            units
                .get(hit.start_offset..hit.end_offset)
                .is_some_and(|span| span.iter().copied().eq(hit.excerpt.matched.encode_utf16()))
        }) {
            return hits
                .iter()
                .map(|hit| (hit.page_match_index, (hit.start_offset, hit.end_offset)))
                .collect();
        }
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
