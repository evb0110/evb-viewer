//! Bidirectional wrapped display text for GPUI 0.3.0.
//!
//! GPUI's `StyledText` and `TextView` shape an entire paragraph into one line
//! first (reordering glyphs right-to-left) and only then wrap that reordered
//! glyph stream from `x = 0`, which puts the last words on row 0 and the first
//! words on the bottom row for wrapped Arabic and Hebrew text (#3593).
//!
//! `BidiText` reuses `crate::text_layout::layout` to wrap lines in logical
//! order first and reorder each line with UAX #9 independently, then paints
//! every row from top to bottom.

use crate::text_layout::{self, BaseDirection, Layout, Shaped};
use gpui::{
    App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Element, ElementId, FontStyle,
    FontWeight, GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, Pixels, ShapedLine, SharedString,
    StrikethroughStyle, Style, TextAlign, TextRun, TextStyle, UnderlineStyle, Window,
    WindowTextSystem, fill, point, px, size,
};
use std::{cell::RefCell, ops::Range, rc::Rc};
use unicode_bidi::{BidiClass, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

const RLM: char = '\u{200f}';

/// Returns `true` when `text` contains any strong right-to-left character
/// (Hebrew, Arabic, Syriac, Thaana, N'Ko, etc.).
pub fn has_rtl(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(bidi_class(ch), BidiClass::R | BidiClass::AL))
}

/// Callback invoked when a link inside [`BidiText`] is clicked.
pub type LinkHandler = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;

/// Wrapped display text laid out in logical line order with per-line UAX #9
/// reordering.
pub struct BidiText {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<(Range<usize>, SharedString)>,
    on_link_click: Option<LinkHandler>,
    max_lines: Option<usize>,
    direction: BaseDirection,
}

impl BidiText {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            highlights: Vec::new(),
            links: Vec::new(),
            on_link_click: None,
            max_lines: None,
            direction: BaseDirection::Auto,
        }
    }

    pub fn with_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.highlights = highlights
            .into_iter()
            .filter(|(range, _)| !range.is_empty() && range.end <= self.text.len())
            .collect();
        self
    }

    pub fn with_links(
        mut self,
        links: Vec<(Range<usize>, SharedString)>,
        on_click: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.links = links
            .into_iter()
            .filter(|(range, _)| !range.is_empty() && range.end <= self.text.len())
            .collect();
        self.on_link_click = (!self.links.is_empty()).then(|| Rc::new(on_click) as LinkHandler);
        self
    }

    pub fn max_lines(mut self, max_lines: usize) -> Self {
        self.max_lines = Some(max_lines);
        self
    }

    #[allow(dead_code)]
    pub fn direction(mut self, direction: BaseDirection) -> Self {
        self.direction = direction;
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
struct FgStyle {
    font_family: SharedString,
    font_weight: FontWeight,
    font_style: FontStyle,
    color: Hsla,
    underline: Option<UnderlineStyle>,
    strikethrough: Option<StrikethroughStyle>,
}

fn fg_at(
    byte_index: usize,
    base: &TextStyle,
    highlights: &[(Range<usize>, HighlightStyle)],
) -> FgStyle {
    let base_font = base.font();
    let mut style = FgStyle {
        font_family: base_font.family,
        font_weight: base_font.weight,
        font_style: base_font.style,
        color: base.color,
        underline: base.underline,
        strikethrough: base.strikethrough,
    };
    for (range, hl) in highlights {
        if range.contains(&byte_index) {
            if let Some(color) = hl.color {
                style.color = color;
            }
            if let Some(weight) = hl.font_weight {
                style.font_weight = weight;
            }
            if let Some(font_style) = hl.font_style {
                style.font_style = font_style;
            }
            if let Some(underline) = hl.underline {
                style.underline = Some(underline);
            }
            if let Some(strikethrough) = hl.strikethrough {
                style.strikethrough = Some(strikethrough);
            }
            if let Some(fade) = hl.fade_out {
                style.color.fade_out(fade);
            }
        }
    }
    style
}

fn bg_at(
    byte_index: usize,
    base: &TextStyle,
    highlights: &[(Range<usize>, HighlightStyle)],
) -> Option<Hsla> {
    let mut bg = base.background_color;
    for (range, hl) in highlights {
        if range.contains(&byte_index)
            && let Some(color) = hl.background_color
        {
            bg = Some(color);
        }
    }
    bg
}

struct Piece {
    parts: Vec<Part>,
}

struct Part {
    x: f32,
    line: ShapedLine,
}

fn piece_glyphs(line: &ShapedLine) -> Vec<(usize, f32)> {
    let mark = if line.text.starts_with(RLM) {
        RLM.len_utf8()
    } else {
        0
    };
    let len = line.text.len().saturating_sub(2 * mark);
    line.runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .filter(|glyph| (mark..mark + len).contains(&glyph.index))
        .map(|glyph| (glyph.index - mark, f32::from(glyph.position.x)))
        .collect()
}

fn lay_out(
    text_system: &WindowTextSystem,
    text: &str,
    width: f32,
    direction: BaseDirection,
    base: &TextStyle,
    font_size: Pixels,
    highlights: &[(Range<usize>, HighlightStyle)],
) -> Layout<Piece> {
    let base_font = base.font();
    text_layout::layout(text, width, direction, &mut |text, range, rtl| {
        let mut segments: Vec<(Range<usize>, FgStyle)> = Vec::new();
        for (offset, grapheme) in text[range.clone()].grapheme_indices(true) {
            let start = range.start + offset;
            let end = start + grapheme.len();
            let fg = fg_at(start, base, highlights);
            match segments.last_mut() {
                Some((seg_range, seg_fg)) if *seg_fg == fg => seg_range.end = end,
                _ => segments.push((start..end, fg)),
            }
        }
        let mut advances = Vec::new();
        let mut shaped: Vec<(f32, ShapedLine)> = Vec::new();
        for (seg_range, fg) in segments {
            let piece = &text[seg_range];
            let mut font = base_font.clone();
            font.family = fg.font_family;
            font.weight = fg.font_weight;
            font.style = fg.font_style;
            let piece_run = TextRun {
                len: piece.len(),
                font,
                color: fg.color,
                background_color: None,
                underline: fg.underline,
                strikethrough: fg.strikethrough,
            };
            let (shaped_text, runs) = if rtl {
                let mark_run = TextRun {
                    len: RLM.len_utf8(),
                    underline: None,
                    strikethrough: None,
                    ..piece_run.clone()
                };
                (
                    format!("{RLM}{piece}{RLM}"),
                    vec![mark_run.clone(), piece_run, mark_run],
                )
            } else {
                (piece.to_owned(), vec![piece_run])
            };
            let line = text_system.shape_line(shaped_text.into(), font_size, &runs, None);
            let glyphs = piece_glyphs(&line);
            let shift = -glyphs.iter().map(|glyph| glyph.1).fold(0.0, f32::min);
            let shifted: Vec<(usize, f32)> =
                glyphs.into_iter().map(|(i, x)| (i, x + shift)).collect();
            advances.extend(text_layout::grapheme_advances(
                piece,
                &shifted,
                f32::from(line.width),
            ));
            shaped.push((shift, line));
        }
        if rtl {
            shaped.reverse();
        }
        let mut parts = Vec::with_capacity(shaped.len());
        let mut x = 0.0;
        for (shift, line) in shaped {
            let width = f32::from(line.width);
            parts.push(Part { x: x + shift, line });
            x += width;
        }
        Shaped {
            advances,
            width: x,
            payload: Piece { parts },
        }
    })
}

fn line_natural_width(line: &text_layout::Line<Piece>) -> f32 {
    line.runs
        .iter()
        .flat_map(|run| run.payload.parts.iter())
        .map(|part| f32::from(part.line.width))
        .sum()
}

struct Measured {
    layout_width: Option<f32>,
    layout: Layout<Piece>,
}

pub struct RequestLayoutState {
    text_style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    max_lines: Option<usize>,
    measured: Rc<RefCell<Option<Measured>>>,
}

pub struct PrepaintState {
    link_hitboxes: Vec<(Hitbox, SharedString)>,
}

impl Element for BidiText {
    type RequestLayoutState = RequestLayoutState;
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.pixel_snap(
            text_style
                .line_height
                .to_pixels(font_size.into(), window.rem_size()),
        );
        let max_lines = self.max_lines.or(text_style.line_clamp);
        let measured: Rc<RefCell<Option<Measured>>> = Rc::new(RefCell::new(None));

        let text = self.text.clone();
        let highlights = self.highlights.clone();
        let direction = self.direction;
        let style_for_measure = text_style.clone();
        let measured_for_measure = measured.clone();

        let layout_id = window.request_measured_layout(
            Style::default(),
            move |known_dimensions, available_space, window, _cx| {
                let wrap_width = if style_for_measure.white_space == gpui::WhiteSpace::Normal {
                    known_dimensions.width.or(match available_space.width {
                        AvailableSpace::Definite(x) => Some(x),
                        _ => None,
                    })
                } else {
                    None
                };
                let (layout_width, layout) = match wrap_width {
                    Some(w) => {
                        let w_px = f32::from(w).max(1.0);
                        (
                            Some(w_px),
                            lay_out(
                                window.text_system(),
                                &text,
                                w_px,
                                direction,
                                &style_for_measure,
                                font_size,
                                &highlights,
                            ),
                        )
                    }
                    None => (
                        None,
                        lay_out(
                            window.text_system(),
                            &text,
                            1.0e6,
                            direction,
                            &style_for_measure,
                            font_size,
                            &highlights,
                        ),
                    ),
                };
                let visible_lines = layout
                    .lines
                    .len()
                    .min(max_lines.unwrap_or(usize::MAX))
                    .max(1);
                let max_natural_width = layout
                    .lines
                    .iter()
                    .take(visible_lines)
                    .map(line_natural_width)
                    .fold(0.0_f32, f32::max);
                let any_rtl = layout.lines.iter().take(visible_lines).any(|line| line.rtl);
                let width = match layout_width {
                    Some(w_px) if any_rtl => px(w_px.max(max_natural_width)).ceil(),
                    Some(w_px) => px(max_natural_width.min(w_px)).ceil(),
                    None => px(max_natural_width).ceil(),
                };
                let height = line_height * (visible_lines as f32);
                if layout_width.is_some() {
                    *measured_for_measure.borrow_mut() = Some(Measured {
                        layout_width,
                        layout,
                    });
                }
                size(width, height)
            },
        );

        (
            layout_id,
            RequestLayoutState {
                text_style,
                font_size,
                line_height,
                max_lines,
                measured,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let actual_w = f32::from(bounds.size.width).max(1.0);
        let needs_layout = state
            .measured
            .borrow()
            .as_ref()
            .and_then(|m| m.layout_width)
            .is_none_or(|w| (w - actual_w).abs() > 0.5);
        if needs_layout {
            let layout = lay_out(
                window.text_system(),
                &self.text,
                actual_w,
                self.direction,
                &state.text_style,
                state.font_size,
                &self.highlights,
            );
            *state.measured.borrow_mut() = Some(Measured {
                layout_width: Some(actual_w),
                layout,
            });
        }

        let mut link_hitboxes = Vec::new();
        if !self.links.is_empty() && self.on_link_click.is_some() {
            let borrow = state.measured.borrow();
            if let Some(measured) = borrow.as_ref() {
                let visible_lines = measured
                    .layout
                    .lines
                    .len()
                    .min(state.max_lines.unwrap_or(usize::MAX));
                for (line_idx, line) in measured.layout.lines.iter().take(visible_lines).enumerate()
                {
                    let y = bounds.top() + state.line_height * (line_idx as f32);
                    for (link_range, url) in &self.links {
                        let mut span: Option<(f32, f32)> = None;
                        let mut push_span = |s: (f32, f32)| {
                            let left = s.0.clamp(0.0, actual_w);
                            let right = s.1.clamp(0.0, actual_w);
                            if right > left {
                                let rect = Bounds::new(
                                    point(bounds.left() + px(left), y),
                                    size(px(right - left), state.line_height),
                                );
                                link_hitboxes.push((
                                    window.insert_hitbox(rect, HitboxBehavior::Normal),
                                    url.clone(),
                                ));
                            }
                        };
                        for cluster in &line.clusters {
                            let overlaps = cluster.range.start < link_range.end
                                && link_range.start < cluster.range.end;
                            if overlaps {
                                match &mut span {
                                    Some((_, right)) if (cluster.left - *right).abs() <= 1.0 => {
                                        *right = right.max(cluster.right);
                                    }
                                    Some(prev) => {
                                        let done = *prev;
                                        *prev = (cluster.left, cluster.right);
                                        push_span(done);
                                    }
                                    None => span = Some((cluster.left, cluster.right)),
                                }
                            } else if let Some(done) = span.take() {
                                push_span(done);
                            }
                        }
                        if let Some(done) = span {
                            push_span(done);
                        }
                    }
                }
            }
        }
        PrepaintState { link_hitboxes }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let actual_w = f32::from(bounds.size.width).max(1.0);
        let borrow = state.measured.borrow();
        let Some(measured) = borrow.as_ref() else {
            return;
        };
        let visible_lines = measured
            .layout
            .lines
            .len()
            .min(state.max_lines.unwrap_or(usize::MAX));

        for (line_idx, line) in measured.layout.lines.iter().take(visible_lines).enumerate() {
            let y = bounds.top() + state.line_height * (line_idx as f32);

            // Paint highlight / style backgrounds from logical cluster geometry so
            // mid-word search highlights never break Arabic cursive joining.
            let mut active_bg: Option<(f32, f32, Hsla)> = None;
            let flush_bg = |window: &mut Window, bg: (f32, f32, Hsla)| {
                let left = bg.0.clamp(0.0, actual_w);
                let right = bg.1.clamp(0.0, actual_w);
                if right > left {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + px(left), y),
                            size(px(right - left), state.line_height),
                        ),
                        bg.2,
                    ));
                }
            };
            for cluster in &line.clusters {
                match bg_at(cluster.range.start, &state.text_style, &self.highlights) {
                    Some(color) => match &mut active_bg {
                        Some((_, right, prev_color))
                            if *prev_color == color && (cluster.left - *right).abs() <= 1.0 =>
                        {
                            *right = right.max(cluster.right);
                        }
                        Some(prev) => {
                            let done = *prev;
                            *prev = (cluster.left, cluster.right, color);
                            flush_bg(window, done);
                        }
                        None => active_bg = Some((cluster.left, cluster.right, color)),
                    },
                    None => {
                        if let Some(done) = active_bg.take() {
                            flush_bg(window, done);
                        }
                    }
                }
            }
            if let Some(done) = active_bg {
                flush_bg(window, done);
            }

            for run in &line.runs {
                for part in &run.payload.parts {
                    let origin = point(bounds.left() + px(run.x + part.x), y);
                    part.line
                        .paint(origin, state.line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
            }

            #[cfg(test)]
            record_painted_line(PaintedLine {
                y: f32::from(y),
                rtl: line.rtl,
                text: self.text[line.range.clone()].to_owned(),
                first_cluster_x: line
                    .clusters
                    .iter()
                    .min_by_key(|c| c.range.start)
                    .map(|c| c.left),
                last_cluster_x: line
                    .clusters
                    .iter()
                    .max_by_key(|c| c.range.end)
                    .map(|c| c.left),
            });
        }

        for (hitbox, _) in &prepaint.link_hitboxes {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        if !prepaint.link_hitboxes.is_empty()
            && let Some(handler) = self.on_link_click.clone()
        {
            let hitboxes = prepaint.link_hitboxes.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && let Some((_, url)) = hitboxes.iter().find(|(hb, _)| hb.is_hovered(window))
                {
                    handler(url, window, cx);
                    cx.stop_propagation();
                }
            });
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct PaintedLine {
    pub(crate) y: f32,
    pub(crate) rtl: bool,
    pub(crate) text: String,
    pub(crate) first_cluster_x: Option<f32>,
    pub(crate) last_cluster_x: Option<f32>,
}

#[cfg(test)]
thread_local! {
    static PAINTED_LINES: RefCell<Option<Vec<PaintedLine>>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn record_painted_line(line: PaintedLine) {
    PAINTED_LINES.with(|slot| {
        if let Some(lines) = slot.borrow_mut().as_mut() {
            lines.push(line);
        }
    });
}

#[cfg(test)]
pub(crate) fn capture_painted_lines<R>(f: impl FnOnce() -> R) -> (R, Vec<PaintedLine>) {
    PAINTED_LINES.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
    let result = f();
    let lines = PAINTED_LINES
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_default();
    (result, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{AppContext as _, Context, Render, div, prelude::*};

    struct BoxHost {
        text: SharedString,
        width: f32,
        max_lines: Option<usize>,
    }

    impl Render for BoxHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut el = BidiText::new(self.text.clone());
            if let Some(limit) = self.max_lines {
                el = el.max_lines(limit);
            }
            div().w(px(self.width)).text_sm().child(el)
        }
    }

    #[test]
    fn wrapped_hebrew_and_arabic_rows_paint_top_to_bottom_in_reading_order() {
        let mut cx = gpui::HeadlessAppContext::new(crate::field::test_text_system());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
        });
        for (label, text, first_word, last_word) in [
            (
                "hebrew",
                "ראשון שני שלישי רביעי חמישי שישי שביעי שמיני תשיעי אחרון",
                "ראשון",
                "אחרון",
            ),
            (
                "arabic",
                "الأول الثاني الثالث الرابع الخامس السادس السابع الثامن التاسع الأخير",
                "الأول",
                "الأخير",
            ),
        ] {
            let window = cx
                .open_window(gpui::size(px(300.), px(400.)), |_, cx| {
                    cx.new(|_| BoxHost {
                        text: SharedString::from(text),
                        width: 110.0,
                        max_lines: None,
                    })
                })
                .unwrap();
            cx.run_until_parked();
            let (_, lines) = capture_painted_lines(|| {
                cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            });
            assert!(
                lines.len() >= 3,
                "{label}: expected at least 3 wrapped rows, got {lines:#?}"
            );
            for pair in lines.windows(2) {
                assert!(
                    pair[0].y < pair[1].y,
                    "{label}: rows must advance top-to-bottom: {lines:#?}"
                );
            }
            assert!(
                lines[0].text.contains(first_word),
                "{label}: row 0 (smallest y) must hold the first word {first_word:?}, got {lines:#?}"
            );
            assert!(
                lines.last().unwrap().text.contains(last_word),
                "{label}: last row (largest y) must hold the last word {last_word:?}, got {lines:#?}"
            );
            assert!(
                lines[0].rtl
                    && lines[0].first_cluster_x.unwrap() > lines[0].last_cluster_x.unwrap(),
                "{label}: row 0 must place its first logical letter to the right of its last letter: {:?}",
                lines[0]
            );
        }
    }
}
