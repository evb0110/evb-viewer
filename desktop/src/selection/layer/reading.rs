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

/// One `Role::TextRun` emitted in the current frame, mapping each AccessKit
/// `character_index` back to a UTF-8 byte offset in its page's inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedRun {
    pub id: NodeId,
    pub page: usize,
    /// Page UTF-8 byte offsets for every `character_index` (`0..=chars`).
    pub offsets: Vec<usize>,
}

impl PublishedRun {
    pub(in crate::selection) fn from_untagged(
        page: usize,
        id: NodeId,
        start: usize,
        lengths: &[u8],
    ) -> Self {
        let mut offsets = Vec::with_capacity(lengths.len() + 1);
        let mut byte = start;
        offsets.push(byte);
        for &len in lengths {
            byte += usize::from(len);
            offsets.push(byte);
        }
        Self { id, page, offsets }
    }

    pub(super) fn from_marked(
        page: usize,
        id: NodeId,
        text: &str,
        spans: &[SelectionSpan],
    ) -> Option<Self> {
        if spans.is_empty() {
            return None;
        }
        let total_chars = text.chars().count();
        let mut offsets = vec![None; total_chars + 1];
        for span in spans {
            let Some(slice) =
                text.get(span.run_byte_start..span.run_byte_start + span.page_byte_len)
            else {
                continue;
            };
            let mut char_offset = 0usize;
            for (local_byte, _) in slice.char_indices() {
                if let Some(slot) = offsets.get_mut(span.run_char_prefix + char_offset) {
                    *slot = Some(span.page_byte_start + local_byte);
                }
                char_offset += 1;
            }
            if let Some(slot) = offsets.get_mut(span.run_char_prefix + char_offset) {
                *slot = Some(span.page_byte_start + span.page_byte_len);
            }
        }
        // Fill any synthetic joining space between spans from its preceding boundary.
        let mut last = offsets.iter().copied().flatten().next()?;
        let resolved = offsets
            .into_iter()
            .map(|slot| {
                if let Some(byte) = slot {
                    last = byte;
                }
                last
            })
            .collect();
        Some(Self {
            id,
            page,
            offsets: resolved,
        })
    }
}

/// Resolves an AccessKit `TextSelection` against this frame's published text runs.
pub fn resolve_text_selection(
    runs: &[PublishedRun],
    selection: &TextSelection,
) -> Option<((usize, usize), (usize, usize))> {
    let locate = |pos: TextPosition| {
        let run = runs.iter().find(|run| run.id == pos.node)?;
        let byte = run.offsets.get(pos.character_index).copied()?;
        Some((run.page, byte))
    };
    Some((locate(selection.anchor)?, locate(selection.focus)?))
}
