//! The words a text mark covers, read back from the page's text.
use super::{Inventory, copy::collapse_paragraphs};
use crate::{layout::PageBox, pilot_edit::geometry::Rect};
use std::ops::Range;

impl Inventory {
    /// The text whose glyphs have their middle inside `marks`, in reading order and as one
    /// passage: line ends become spaces, and a word split at a line end is joined again.
    pub(crate) fn words_under(&self, page: PageBox, marks: &[Rect]) -> String {
        let rects: Vec<_> = marks
            .iter()
            .filter_map(|mark| mark.pdf(page).ok())
            .collect();
        let taken = self
            .marked_bytes(&rects)
            .into_iter()
            .map(|bytes| self.whole_graphemes(bytes));
        let mut text = String::new();
        let mut end = None;
        for bytes in taken {
            if let Some(end) = end
                && bytes.start > end
            {
                let gap = &self.text[end..bytes.start];
                text.push_str(if gap.chars().all(char::is_whitespace) {
                    gap
                } else {
                    // Unmarked words lie between.
                    "\n"
                });
            }
            let start = bytes.start.max(end.unwrap_or(0));
            if start < bytes.end {
                text.push_str(&self.text[start..bytes.end]);
                end = Some(bytes.end);
            }
        }
        // Page text can hold empty lines between the lines of one paragraph.
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        collapse_paragraphs(&lines.join("\n"))
    }

    fn whole_graphemes(&self, bytes: Range<usize>) -> Range<usize> {
        let first = self.stops.partition_point(|stop| stop.byte <= bytes.start);
        let last = self.stops.partition_point(|stop| stop.byte < bytes.end);
        let at = |index: usize| self.stops.get(index).map(|stop| stop.byte);
        at(first.saturating_sub(1)).unwrap_or(bytes.start)..at(last).unwrap_or(bytes.end)
    }
}
