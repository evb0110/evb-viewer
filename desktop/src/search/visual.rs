//! One result window projected onto the text the reader actually placed.
//! OCR decoding can give the index different separators or extra text.
//! When offsets disagree, recover the requested occurrences by page ordinal.
use super::{Hit, Query};
use regex::{Regex, RegexBuilder};
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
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
        let mut byte = 0;
        let mut utf16 = 0;
        pattern
            .find_iter(text)
            .filter(|m| !m.is_empty())
            .filter(|m| {
                !query.whole_word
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
        Regex::new(r"\s+")
            .unwrap()
            .split(&query.text)
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(r"\s+")
    };
    RegexBuilder::new(&expression)
        .case_insensitive(!query.match_case)
        .build()
        .ok()
}

// The engine's WORD_CHARACTER_CLASS.
fn word(c: char) -> bool {
    matches!(c, '_' | '\'' | '’')
        || matches!(
            c.general_category_group(),
            GeneralCategoryGroup::Letter
                | GeneralCategoryGroup::Number
                | GeneralCategoryGroup::Mark
        )
}
