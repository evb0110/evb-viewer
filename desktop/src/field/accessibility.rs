//! The focused input owns the text selection. Its child lays out the text
//! during prepaint, before GPUI asks the input for its synthetic children.
//! Publish that same geometry, in logical text order, once per active frame.
use super::{Affinity, Field, Layout, Mode, Piece, line_y};
use accesskit::{
    Action, ActionData, Node, NodeId, Rect, Role, TextDirection, TextPosition, TextSelection,
};
use evb_ui::text_layout::Cluster;
use gpui::{
    A11ySubtreeBuilder, Bounds, Context, Div, Pixels, Stateful, StatefulInteractiveElement,
};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

#[derive(Default)]
pub(super) struct Text {
    prepared: Cell<Option<Frame>>,
    published: OnceCell<Vec<Span>>,
}

struct Frame {
    runs: Vec<Run>,
    anchor: usize,
    head: usize,
    affinity: Affinity,
}

struct Run {
    line: usize,
    node: Node,
    /// Whole-field UTF-8 offsets, including the stop after the last character.
    offsets: Vec<usize>,
    end: usize,
}

struct Span {
    id: NodeId,
    offsets: Vec<usize>,
    // A hard newline belongs to the text run but the caret after it belongs
    // to the next line. A soft wrap has two valid positions for one offset.
    end: usize,
}

fn position(spans: &[Span], byte: usize, affinity: Affinity) -> Option<TextPosition> {
    let mut positions = spans
        .iter()
        .filter(|span| span.offsets[0] <= byte && byte <= span.end);
    let span = match affinity {
        Affinity::Upstream => positions.next(),
        Affinity::Downstream => positions.next_back(),
    }?;
    Some(TextPosition {
        node: span.id,
        character_index: span.offsets.partition_point(|&start| start <= byte) - 1,
    })
}

/// Takes text from dictation and other assistive tools, which hand over a field's whole new text.
pub(super) fn accept_value(input: Stateful<Div>, cx: &Context<Field>) -> Stateful<Div> {
    let entity = cx.entity();
    input.on_a11y_action(Action::SetValue, move |data, window, cx| {
        if let Some(ActionData::Value(text)) = data {
            entity.update(cx, |field, cx| field.accept_value(text, window, cx));
        }
    })
}

impl Text {
    pub(super) fn attach(
        self: Rc<Self>,
        input: Stateful<Div>,
        cx: &Context<Field>,
    ) -> Stateful<Div> {
        let entity = cx.entity();
        input.on_a11y_action(Action::SetTextSelection, move |data, window, cx| {
            let Some(ActionData::SetTextSelection(selection)) = data else {
                return;
            };
            let byte = |pos: TextPosition| {
                let span = self.published.get()?.iter().find(|s| s.id == pos.node)?;
                span.offsets.get(pos.character_index).copied()
            };
            let (Some(anchor), Some(head)) = (byte(selection.anchor), byte(selection.focus)) else {
                return;
            };
            entity.update(cx, |field, cx| {
                if field.disabled
                    || field.mode == Mode::Pending
                    || field.composition.is_some()
                    || field.laid_out != field.text
                {
                    return;
                }
                window.focus(&field.focus_handle, cx);
                field.anchor = anchor;
                field.goal_x = None;
                field.set_caret(head, Affinity::Downstream, true, window, cx);
            });
        })
    }

    pub(super) fn prepare(
        &self,
        field: &Field,
        layout: &Layout<Piece>,
        bounds: Bounds<Pixels>,
        first: usize,
        scroll_x: f32,
        scale: f32,
    ) {
        self.prepared.set(Some(Frame {
            runs: runs(
                &field.text,
                layout,
                bounds,
                first,
                scroll_x,
                scale,
                field.line_height,
            ),
            anchor: field.anchor,
            head: field.head,
            affinity: field.affinity,
        }));
    }

    pub(super) fn publish(&self, builder: &mut A11ySubtreeBuilder) {
        let Some(frame) = self.prepared.take() else {
            return;
        };
        let mut spans = Vec::with_capacity(frame.runs.len());
        let mut runs = frame.runs.into_iter().enumerate().peekable();
        let mut previous = None;
        while let Some((index, mut run)) = runs.next() {
            let id = builder.synthetic_node_id(index);
            if let Some(previous) = previous {
                run.node.set_previous_on_line(previous);
            }
            previous = None;
            if runs.peek().is_some_and(|(_, next)| next.line == run.line) {
                run.node
                    .set_next_on_line(builder.synthetic_node_id(index + 1));
                previous = Some(id);
            }
            if builder.push_child(id, run.node) {
                spans.push(Span {
                    id,
                    offsets: run.offsets,
                    end: run.end,
                });
            }
        }
        if let Some(focus) = position(&spans, frame.head, frame.affinity) {
            let anchor = if frame.anchor == frame.head {
                focus
            } else {
                position(&spans, frame.anchor, Affinity::Downstream).unwrap_or(focus)
            };
            builder
                .parent_node()
                .set_text_selection(TextSelection { anchor, focus });
        }
        let _ = self.published.set(spans);
    }
}

fn runs<P>(
    text: &str,
    layout: &Layout<P>,
    bounds: Bounds<Pixels>,
    first: usize,
    scroll_x: f32,
    scale: f32,
    line_height: f32,
) -> Vec<Run> {
    let x = f32::from(bounds.left()) - scroll_x;
    let mut result = Vec::new();
    for (index, line) in layout.lines.iter().enumerate() {
        let top = f32::from(bounds.top()) + line_y(index, first, line_height);
        let newline = text.as_bytes().get(line.range.end) == Some(&b'\n');
        // An AccessKit run has exactly one direction. Don't make an RTL
        // selection span the intervening LTR text in a mixed paragraph.
        let mut clusters: Vec<&Cluster> = line.clusters.iter().collect();
        clusters.sort_unstable_by_key(|c| c.range.start);
        let groups = clusters.chunk_by(|a, b| {
            a.rtl == b.rtl
                && (if a.rtl {
                    a.left - b.right
                } else {
                    b.left - a.right
                })
                .abs()
                    < 0.5
        });
        for group in groups.chain(clusters.is_empty().then_some(&[][..])) {
            let rtl = group.first().map_or(line.rtl, |c| c.rtl);
            let start = group.first().map_or(line.range.start, |c| c.range.start);
            let end = group.last().map_or(line.range.end, |c| c.range.end);
            let left = group
                .first()
                .zip(group.last())
                .map_or(line.empty_x, |(a, b)| a.left.min(b.left));
            let right = group
                .first()
                .zip(group.last())
                .map_or(line.empty_x, |(a, b)| a.right.max(b.right));
            let mut offsets = Vec::new();
            let mut positions = Vec::new();
            let mut widths = Vec::new();
            for c in group {
                let leading = if rtl { right - c.right } else { c.left - left };
                offsets.push(c.range.start);
                positions.push(leading * scale);
                widths.push((c.right - c.left) * scale);
                // AccessKit stores each character length in one byte. A long
                // combining sequence must never truncate or split a UTF-8 scalar.
                if c.range.len() > u8::MAX as usize {
                    for (i, _) in text[c.range.clone()].char_indices().skip(1) {
                        offsets.push(c.range.start + i);
                        positions.push(leading * scale);
                        widths.push(0.);
                    }
                }
            }
            let mut stop = end;
            if newline && end == line.range.end {
                offsets.push(end);
                positions.push((right - left) * scale);
                widths.push(0.);
                stop += 1;
            }
            offsets.push(stop);
            let mut node = Node::new(Role::TextRun);
            node.set_value(&text[start..stop]);
            node.set_character_lengths(
                offsets
                    .windows(2)
                    .map(|w| (w[1] - w[0]) as u8)
                    .collect::<Vec<_>>(),
            );
            node.set_character_positions(positions);
            node.set_character_widths(widths);
            node.set_text_direction(if rtl {
                TextDirection::RightToLeft
            } else {
                TextDirection::LeftToRight
            });
            node.set_bounds(Rect {
                x0: f64::from((x + left) * scale),
                x1: f64::from((x + right) * scale),
                y0: f64::from(top * scale),
                y1: f64::from((top + line_height) * scale),
            });
            result.push(Run {
                line: index,
                node,
                offsets,
                end,
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::LINE_HEIGHT;
    use super::*;
    use evb_ui::text_layout::{self, BaseDirection, Shaped};
    use gpui::{point, px, size};
    use unicode_segmentation::UnicodeSegmentation;

    fn shape(text: &str, width: f32, first: usize) -> Vec<Run> {
        let layout =
            text_layout::layout(text, width, BaseDirection::Auto, &mut |text, range, _| {
                let count = text[range].graphemes(true).count();
                Shaped {
                    advances: vec![10.; count],
                    width: count as f32 * 10.,
                    payload: (),
                }
            });
        runs(
            text,
            &layout,
            Bounds::new(point(px(8.), px(60.)), size(px(width), px(70.))),
            first,
            0.,
            2.,
            LINE_HEIGHT,
        )
    }

    #[test]
    fn soft_wrap_has_two_caret_positions_but_newline_has_one() {
        let lines = shape("abcd\n\né", 20., 1);
        let content = lines
            .iter()
            .map(|r| r.node.value().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(content, ["ab", "cd\n", "\n", "é"]);
        assert_eq!(lines[1].node.bounds().unwrap().y0, 120.);
        assert_eq!(lines[1].node.character_widths().unwrap(), [20., 20., 0.]);
        let spans = lines
            .into_iter()
            .enumerate()
            .map(|(i, run)| Span {
                id: NodeId(i as u64),
                offsets: run.offsets,
                end: run.end,
            })
            .collect::<Vec<_>>();
        let at = |byte, affinity| {
            let pos = position(&spans, byte, affinity).unwrap();
            (pos.node.0, pos.character_index)
        };
        assert_eq!(at(2, Affinity::Upstream), (0, 2));
        assert_eq!(at(2, Affinity::Downstream), (1, 0));
        assert_eq!(at(4, Affinity::Downstream), (1, 2));
        assert_eq!(at(5, Affinity::Upstream), (2, 0));
        assert_eq!(at(6, Affinity::Downstream), (3, 0));
        assert_eq!(at(8, Affinity::Upstream), (3, 1));
    }

    #[test]
    fn bidirectional_text_uses_logical_offsets_and_scaled_visual_rects() {
        let text = "a\u{301}אבb";
        let parts = shape(text, 150., 0);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].node.character_lengths(), [3]);
        assert_eq!(parts[1].node.value(), Some("אב"));
        assert_eq!(
            parts[1].node.text_direction(),
            Some(TextDirection::RightToLeft)
        );
        assert_eq!(parts[1].node.character_positions().unwrap(), [0., 20.]);
        let rect = parts[1].node.bounds().unwrap();
        assert_eq!((rect.x0, rect.x1), (36., 76.));
        assert_eq!(parts[1].offsets, [3, 5, 7]);
        assert_eq!(parts[2].offsets, [7, 8]);
        let empty = shape("", 120., 0);
        assert_eq!(empty[0].offsets, [0]);
        let long = format!("x{}", "\u{301}".repeat(134));
        let wide = shape(&long, 120., 0);
        let lengths = wide[0].node.character_lengths();
        assert_eq!(
            lengths.iter().map(|&n| n as usize).sum::<usize>(),
            long.len()
        );
        assert!(wide[0].offsets.iter().all(|&n| long.is_char_boundary(n)));
    }

    #[test]
    fn horizontal_scroll_shifts_accesskit_run_bounds_at_1x_and_2x() {
        let text = "a".repeat(40);
        let layout = text_layout::layout(
            &text,
            10_000.,
            BaseDirection::Auto,
            &mut |text, range, _| {
                let count = text[range].graphemes(true).count();
                Shaped {
                    advances: vec![8.; count],
                    width: count as f32 * 8.,
                    payload: (),
                }
            },
        );
        let bounds = Bounds::new(point(px(20.), px(10.)), size(px(100.), px(20.)));
        let scroll_x = 224.0;
        let at_2x = runs(&text, &layout, bounds, 0, scroll_x, 2.0, LINE_HEIGHT);
        let rect_2x = at_2x[0].node.bounds().unwrap();
        // Right edge of 320px text scrolled by 224px inside x=20 field: (20 + 320 - 224) * 2 = 232.
        assert!((rect_2x.x1 - 232.0).abs() < 0.01, "got {rect_2x:?}");
        let at_1x = runs(&text, &layout, bounds, 0, scroll_x, 1.0, LINE_HEIGHT);
        let rect_1x = at_1x[0].node.bounds().unwrap();
        assert!((rect_1x.x1 - 116.0).abs() < 0.01, "got {rect_1x:?}");
    }
}
