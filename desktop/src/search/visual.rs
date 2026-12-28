//! One result window projected onto the text the reader actually placed.
//! OCR decoding can give the index different separators or extra text.
//! A connected search rematches drifted pages on its existing engine worker.
use super::{Event, Hit, PageText, Query, Search, Window, Work, text::space as is_space};
use futures::channel::mpsc::UnboundedSender;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

/// Match once per placed page, shared by painting, scrolling and the current
/// result rectangle. A new results window gets a fresh projection.
#[derive(Default)]
pub(crate) struct Visuals {
    pages: RefCell<HashMap<u32, Ranges>>,
    worker: Option<(mpsc::Sender<Work>, UnboundedSender<Event>)>,
    window: u64,
    pending: Cell<Option<u32>>,
    stop: Arc<AtomicBool>,
}

pub(super) type Ranges = HashMap<usize, (usize, usize)>;

impl Visuals {
    pub(crate) fn connected(search: &Search) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            worker: Some((search.requests.clone(), search.events.clone())),
            window: NEXT.fetch_add(1, Ordering::Relaxed),
            pages: Default::default(),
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
        let ranges = if hits.iter().all(|hit| exact_hit(&units, hit)) {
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
            Ranges::new()
        };
        let result = ranges.get(&hit.page_match_index).copied();
        self.pages.borrow_mut().insert(hit.page_number, ranges);
        result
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
        // Preserve repeated lines only when the entire sequence of excerpts
        // agrees. A deletion and an insertion can leave the count unchanged.
        if self
            .hits
            .first()
            .is_some_and(|hit| hit.page_match_index == 0)
            && self.hits.len() == placed.results.len()
            && self
                .hits
                .iter()
                .zip(&placed.results)
                .all(|(old, new)| old.excerpt == new.excerpt)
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
pub(crate) fn exact_hit(units: &[u16], hit: &Hit) -> bool {
    let excerpt = &hit.excerpt;
    units
        .get(hit.start_offset..hit.end_offset)
        .is_some_and(|span| span.iter().copied().eq(excerpt.matched.encode_utf16()))
        && {
            let left = excerpt.before.encode_utf16().collect::<Vec<_>>();
            reads(
                units[..hit.start_offset].iter().rev(),
                left.into_iter().rev(),
            ) && reads(units[hit.end_offset..].iter(), excerpt.after.encode_utf16())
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
            ("日本", "日本"),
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
        let extra = matches.results.pop().unwrap();
        assert!(request.ranges(&matches).is_empty());
        matches.results.push(extra);
        matches.results[0].excerpt.after = green.excerpt.after;
        assert!(request.ranges(&matches).is_empty());
    }

    #[test]
    fn printed_disconnected_hit_never_jumps_to_a_different_occurrence() {
        let found = hit(0, 5, "كِتاب");
        let query = Query {
            text: "كتاب".into(),
            ..Query::default()
        };
        assert_eq!(
            Visuals::default().range(" كِتاب كتاب", &query, std::slice::from_ref(&found), &found),
            None
        );
    }
}
