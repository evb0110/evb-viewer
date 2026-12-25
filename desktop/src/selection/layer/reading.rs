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
        // highlight, but slice only its ends: this runs on every frame. Only
        // endpoints in this frame can map to actual nodes.
        let (first, last) = (a.min(b), a.max(b));
        let pages = first.page..=last.page;
        if !pages.clone().all(|number| self.resident(number).is_some()) {
            return None;
        }
        let slice = |number: usize| {
            let selected = self.slice_page(self.resident(number)?, number, first, last)?;
            (!selected.text.is_empty()).then_some((number, selected.bytes))
        };
        let (start_page, start) = pages.clone().find_map(slice)?;
        let (end_page, end) = pages.rev().find_map(slice)?;
        let mut anchor = Endpoint::new(start_page, start.start);
        let mut focus = Endpoint::new(end_page, end.end);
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
