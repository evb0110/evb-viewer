//! Map the current PDF selection onto this frame's actual AccessKit text runs.
//! Page offsets are UTF-16, the inventory slices by byte, and these runs use
//! one character length per selectable cluster.
use super::{Layer, State};
use accesskit::{NodeId, TextPosition, TextSelection};

/// One trimmed marked-content slice inside a synthesized `TextRun` node.
#[derive(Clone, Debug)]
pub(super) struct SelectionSpan {
    pub(super) page_byte_start: usize,
    pub(super) page_byte_len: usize,
    pub(super) run_byte_start: usize,
    pub(super) run_char_prefix: usize,
}

#[derive(Clone, Copy)]
pub(in crate::selection) struct Reading {
    anchor: Endpoint,
    focus: Endpoint,
}

#[derive(Clone, Copy)]
struct Endpoint {
    page: usize,
    byte: usize,
    position: Option<TextPosition>,
}

impl Endpoint {
    fn new(page: usize, byte: usize) -> Self {
        Self {
            page,
            byte,
            position: None,
        }
    }
}

impl Layer {
    pub(in crate::selection) fn reading_selection(&self) -> Option<Reading> {
        let (a, b) = self.range?;
        if a == b {
            let State::Ready(text) = &self.pages.get(&a.page)?.state else {
                return None;
            };
            let byte = text.select(a.offset, a.offset).ok()?.bytes.start;
            return Some(Reading {
                anchor: Endpoint::new(a.page, byte),
                focus: Endpoint::new(a.page, byte),
            });
        }
        // Use the same validated, complete range as Copy and the painted
        // highlight. Only endpoints in this frame can map to actual nodes.
        let selected = self.selected();
        let (first, start) = selected.first()?;
        let (last, end) = selected.last()?;
        let mut anchor = Endpoint::new(*first, start.bytes.start);
        let mut focus = Endpoint::new(*last, end.bytes.end);
        if a > b {
            std::mem::swap(&mut anchor, &mut focus);
        }
        Some(Reading { anchor, focus })
    }
}

impl Reading {
    pub(in crate::selection) fn run(
        &mut self,
        page: usize,
        id: NodeId,
        start: usize,
        lengths: &[u8],
    ) {
        for point in [&mut self.anchor, &mut self.focus] {
            if page != point.page || point.byte < start {
                continue;
            }
            let mut byte = start;
            let mut index = 0;
            while byte < point.byte && index < lengths.len() {
                byte += usize::from(lengths[index]);
                index += 1;
            }
            if byte == point.byte {
                point.position = Some(TextPosition {
                    node: id,
                    character_index: index,
                });
            }
        }
    }

    /// Tagged text joins trimmed marked-content fragments with one space.
    /// Never point to a label, alternate text or a link as a text run.
    pub(super) fn marked_spans(
        &mut self,
        page: usize,
        id: NodeId,
        text: &str,
        spans: &[SelectionSpan],
    ) {
        for span in spans {
            let start = span.page_byte_start;
            let end = start + span.page_byte_len;
            for point in [&mut self.anchor, &mut self.focus] {
                if page == point.page && (start..=end).contains(&point.byte) {
                    let local_end = span.run_byte_start + (point.byte - start);
                    let chars = text
                        .get(span.run_byte_start..local_end)
                        .map_or(0, |slice| slice.chars().count());
                    point.position = Some(TextPosition {
                        node: id,
                        character_index: span.run_char_prefix + chars,
                    });
                }
            }
        }
    }

    pub(in crate::selection) fn finish(self) -> Option<TextSelection> {
        Some(TextSelection {
            anchor: self.anchor.position?,
            focus: self.focus.position?,
        })
    }
}

/// Mirror AccessKit's compact cluster lengths. Only tagged runs have synthetic
/// joins. Keep their original spans rather than expanding every byte to usize.
#[derive(Clone, Debug)]
pub struct PublishedRun {
    pub(in crate::selection) id: NodeId,
    pub(in crate::selection) page: usize,
    start: usize,
    lengths: Vec<u8>,
    spans: Vec<SelectionSpan>,
}

impl PublishedRun {
    pub(in crate::selection) fn from_untagged(
        page: usize,
        id: NodeId,
        start: usize,
        lengths: &[u8],
    ) -> Self {
        Self {
            id,
            page,
            start,
            lengths: lengths.to_vec(),
            spans: Vec::new(),
        }
    }

    pub(super) fn from_marked(
        page: usize,
        id: NodeId,
        lengths: &[u8],
        spans: &[SelectionSpan],
    ) -> Self {
        Self {
            id,
            page,
            start: 0,
            lengths: lengths.to_vec(),
            spans: spans.to_vec(),
        }
    }

    pub fn contains(&self, pos: TextPosition) -> bool {
        self.id == pos.node && pos.character_index <= self.lengths.len()
    }

    fn byte(&self, index: usize) -> usize {
        let (prefix, start) = self
            .spans
            .iter()
            .rev()
            .find(|span| span.run_char_prefix <= index)
            .map_or((0, self.start), |span| {
                (span.run_char_prefix, span.page_byte_start)
            });
        start
            + self.lengths[prefix..index]
                .iter()
                .map(|&n| usize::from(n))
                .sum::<usize>()
    }
}

/// Resolves an AccessKit `TextSelection` against this frame's published text runs.
pub fn resolve_text_selection(
    layer: &Layer,
    runs: &[PublishedRun],
    selection: &TextSelection,
) -> Option<((usize, usize), (usize, usize))> {
    let locate = |pos: TextPosition| {
        let index = runs.iter().position(|run| run.contains(pos))?;
        Some((index, pos.character_index))
    };
    let anchor = locate(selection.anchor)?;
    let focus = locate(selection.focus)?;
    let first = anchor.min(focus);
    let last = anchor.max(focus);
    // The editor represents one interval in page order. Only whitespace may
    // separate spoken fragments, including at run and page boundaries.
    let mut previous = None;
    for (i, run) in runs.iter().enumerate().take(last.0 + 1).skip(first.0) {
        let start = if i == first.0 { first.1 } else { 0 };
        let end = if i == last.0 {
            last.1
        } else {
            run.lengths.len()
        };
        let text = layer.resident(run.page)?.text();
        let begin = run.byte(start);
        if let Some((page, byte)) = previous {
            let gap = if page == run.page {
                text.get(byte..begin)?
            } else {
                if page + 1 != run.page
                    || !layer.resident(page)?.text().get(byte..)?.trim().is_empty()
                {
                    return None;
                }
                text.get(..begin)?
            };
            if !gap.trim().is_empty() {
                return None;
            }
        }
        for [left, right] in run.spans.array_windows() {
            if (start..end).contains(&(right.run_char_prefix - 1))
                && !text
                    .get(left.page_byte_start + left.page_byte_len..right.page_byte_start)?
                    .trim()
                    .is_empty()
            {
                return None;
            }
        }
        previous = Some((run.page, run.byte(end)));
    }
    let point = |(i, ch): (usize, usize)| (runs[i].page, runs[i].byte(ch));
    Some((point(anchor), point(focus)))
}
