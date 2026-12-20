//! Map the current PDF selection onto this frame's actual AccessKit text runs.
//! Page offsets are UTF-16, the inventory slices by byte, and these runs use
//! one character length per selectable cluster.
use super::{Layer, Selection, State};
use accesskit::{NodeId, TextPosition, TextSelection};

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
        // highlight. An unmounted or unread interior page invalidates both.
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
    pub(super) fn marked(&mut self, page: usize, id: NodeId, content: &[Selection<'_>]) {
        let mut prefix = 0;
        for item in content {
            let text = item.text.trim();
            if text.is_empty() {
                continue;
            }
            let start = item.bytes.start + item.text.len() - item.text.trim_start().len();
            for point in [&mut self.anchor, &mut self.focus] {
                if page == point.page && (start..=start + text.len()).contains(&point.byte) {
                    point.position = Some(TextPosition {
                        node: id,
                        character_index: prefix + text[..point.byte - start].chars().count(),
                    });
                }
            }
            prefix += text.chars().count() + 1;
        }
    }

    pub(in crate::selection) fn finish(self) -> Option<TextSelection> {
        Some(TextSelection {
            anchor: self.anchor.position?,
            focus: self.focus.position?,
        })
    }
}
