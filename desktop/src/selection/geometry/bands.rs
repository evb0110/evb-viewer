//! AccessKit requires logical text order, one direction per run and device
//! coordinates. Use the same visual clusters and advances as hit testing.
use super::super::{Inventory, project};
use accesskit::{Node, Rect, Role, TextDirection};
use unicode_segmentation::UnicodeSegmentation;

impl Inventory {
    /// The starting byte and node of each exposed span. On highly fragmented
    /// pages keep the complete text in one node instead of truncating it.
    pub(in crate::selection) fn text_nodes(
        &self,
        matrix: [f64; 6],
        scale: f32,
        page: Rect,
        limit: usize,
    ) -> Vec<(usize, Node)> {
        if self.runs.is_empty() && !self.text.is_empty() {
            let mut node = Node::new(Role::TextRun);
            node.set_bounds(page);
            node.set_value(self.text());
            node.set_character_lengths(
                self.text
                    .chars()
                    .map(|c| c.len_utf8() as u8)
                    .collect::<Vec<_>>(),
            );
            return vec![(0, node)];
        }
        let mut nodes = Vec::new();
        for (i, run) in self.runs.iter().enumerate() {
            let mut left = 0.;
            let mut bands = Vec::new();
            for group in run.clusters.chunk_by(|a, b| {
                a.rtl == b.rtl
                    && if a.rtl {
                        a.bytes.start == b.bytes.end
                    } else {
                        a.bytes.end == b.bytes.start
                    }
            }) {
                let first = &group[0];
                let last = &group[group.len() - 1];
                let start = first.bytes.start.min(last.bytes.start);
                let end = first.bytes.end.max(last.bytes.end);
                bands.push((start, end, left, group));
                left = last.end;
            }
            bands.sort_unstable_by_key(|b| b.0);
            for (mut start, mut end, left, group) in bands {
                if nodes.len() >= limit {
                    let mut node = Node::new(Role::TextRun);
                    node.set_bounds(page);
                    node.set_value(self.text());
                    node.set_character_lengths(
                        self.text
                            .chars()
                            .map(|c| c.len_utf8() as u8)
                            .collect::<Vec<_>>(),
                    );
                    return vec![(0, node)];
                }
                let rtl = group[0].rtl;
                let right = group[group.len() - 1].end;
                let quad = run.quad(left, right);
                let (rect, direction, extent) = device_band(quad, matrix, scale, rtl);
                let mut positions = Vec::new();
                let mut widths = Vec::new();
                let mut lengths = Vec::new();
                let mut words = Vec::new();
                let mut append = |range: std::ops::Range<usize>, position: f64, width: f64| {
                    // An unusually long cluster may exceed AccessKit's byte
                    // limit. Its pieces still occupy the same painted band.
                    let mut push = |len| {
                        lengths.push(len);
                        positions.push((extent * position) as f32);
                        widths.push((extent * width) as f32);
                    };
                    if let Ok(len) = u8::try_from(range.len()) {
                        push(len);
                    } else {
                        for ch in self.text[range].chars() {
                            push(ch.len_utf8() as u8);
                        }
                    }
                };
                // Empty items can add line breaks before the first glyph.
                if nodes.is_empty() {
                    for byte in 0..start {
                        append(byte..byte + 1, 0., 0.);
                    }
                    start = 0;
                }
                for j in 0..group.len() {
                    let k = if rtl { group.len() - 1 - j } else { j };
                    let from = if k == 0 { left } else { group[k - 1].end };
                    let to = group[k].end;
                    let offset = if rtl { right - to } else { from - left };
                    let span = right - left;
                    append(group[k].bytes.clone(), offset / span, (to - from) / span);
                }
                if end == run.bytes.end {
                    let next = self
                        .runs
                        .get(i + 1)
                        .map_or(self.text.len(), |r| r.bytes.start);
                    for byte in end..next {
                        append(byte..byte + 1, 1., 0.);
                    }
                    end = next;
                }
                let text = &self.text[start..end];
                let mut at = 0;
                let mut index = 0;
                for (byte, word) in text.split_word_bound_indices() {
                    if word.trim().is_empty() {
                        continue;
                    }
                    while at < byte {
                        at += usize::from(lengths[index]);
                        index += 1;
                    }
                    if at == byte
                        && let Ok(n) = u8::try_from(index)
                    {
                        words.push(n);
                    }
                }
                let mut node = Node::new(Role::TextRun);
                node.set_value(text);
                node.set_bounds(rect);
                node.set_text_direction(direction);
                node.set_character_lengths(lengths);
                node.set_character_positions(positions);
                node.set_character_widths(widths);
                node.set_word_starts(words);
                nodes.push((start, node));
            }
        }
        nodes
    }
}

/// Project the text-relative quad before choosing a screen direction. In
/// particular, a rotated vertical run can advance right to left on screen.
fn device_band(
    quad: [f64; 8],
    matrix: [f64; 6],
    scale: f32,
    rtl: bool,
) -> (Rect, TextDirection, f64) {
    let points = project(&[quad], matrix)
        .next()
        .unwrap()
        .map(|v| v * f64::from(scale));
    let mut rect = Rect::new(points[0], points[1], points[0], points[1]);
    for &[x, y] in &points.as_chunks::<2>().0[1..] {
        rect = rect.union_pt((x, y).into());
    }
    let sign = if rtl { -1. } else { 1. };
    let dx = (points[2] - points[0]) * sign;
    let dy = (points[3] - points[1]) * sign;
    let (direction, extent) = if dx.abs() >= dy.abs() {
        (
            if dx >= 0. {
                TextDirection::LeftToRight
            } else {
                TextDirection::RightToLeft
            },
            rect.width(),
        )
    } else {
        (
            if dy >= 0. {
                TextDirection::TopToBottom
            } else {
                TextDirection::BottomToTop
            },
            rect.height(),
        )
    };

    (rect, direction, extent)
}
