//! Bidirectional line layout for editable text (D13, section 8.2).
//!
//! GPUI shapes each directional run. This module owns what GPUI 0.3.0 gets
//! wrong for right-to-left text: line breaking in logical order, UAX #9
//! reordering per line, and caret, hit-test and selection geometry. The
//! breaking and reordering rules are the ones `native/pdf-page-ops`
//! `text_layout.rs` uses for FreeText appearances: grapheme clusters, UAX #14
//! break opportunities, trailing spaces that hang, one bidi paragraph per line
//! of text.
use std::ops::Range;
use unicode_bidi::{Level, ParagraphBidiInfo};
use unicode_segmentation::UnicodeSegmentation;

/// The paragraph base direction: from the first strong character, or forced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseDirection {
    Auto,
    Ltr,
    Rtl,
}

impl BaseDirection {
    fn level(self) -> Option<Level> {
        match self {
            Self::Auto => None,
            Self::Ltr => Some(Level::ltr()),
            Self::Rtl => Some(Level::rtl()),
        }
    }
}

/// Which side of an offset the caret belongs to where one offset has two
/// positions: a soft line wrap or a change of direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Affinity {
    /// With the character that follows the offset.
    Downstream,
    /// With the character that precedes the offset.
    Upstream,
}

/// One shaped piece of text in a single direction.
pub struct Shaped<P> {
    /// Advance of each grapheme cluster, in logical order.
    pub advances: Vec<f32>,
    pub width: f32,
    /// What the caller needs to paint the piece.
    pub payload: P,
}

/// A grapheme cluster on a line, in field coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub range: Range<usize>,
    pub left: f32,
    pub right: f32,
    pub rtl: bool,
}

pub struct Run<P> {
    /// Left edge in field coordinates.
    pub x: f32,
    pub payload: P,
}

pub struct Line<P> {
    /// Logical byte range in the whole text, without the line feed.
    pub range: Range<usize>,
    pub rtl: bool,
    /// Runs in visual order, left to right.
    pub runs: Vec<Run<P>>,
    /// Clusters in visual order, left to right.
    pub clusters: Vec<Cluster>,
    /// The caret position of an empty line.
    pub empty_x: f32,
}

pub struct Layout<P> {
    pub lines: Vec<Line<P>>,
}

#[derive(Clone, Copy, Debug)]
struct Stop {
    x: f32,
    offset: usize,
    affinity: Affinity,
    /// Whether this is the right edge of its cluster.
    right_edge: bool,
}

/// Shapes a byte range of the text at one embedding level: whole text,
/// range, right-to-left.
pub type Shape<'a, P> = dyn FnMut(&str, Range<usize>, bool) -> Shaped<P> + 'a;

/// Lays out `text` in lines of at most `width`. `shape` receives the whole
/// text, a byte range at one embedding level and whether that level is
/// right-to-left.
pub fn layout<P>(
    text: &str,
    width: f32,
    direction: BaseDirection,
    shape: &mut Shape<P>,
) -> Layout<P> {
    let mut lines = Vec::new();
    let mut paragraph_start = 0;
    for paragraph_text in text.split('\n') {
        let paragraph = paragraph_start..paragraph_start + paragraph_text.len();
        paragraph_start = paragraph.end + 1;
        let bidi = ParagraphBidiInfo::new(paragraph_text, direction.level());
        let rtl = bidi.paragraph_level.is_rtl();
        if paragraph_text.is_empty() {
            lines.push(Line {
                range: paragraph.clone(),
                rtl,
                runs: Vec::new(),
                clusters: Vec::new(),
                empty_x: if rtl { width } else { 0.0 },
            });
            continue;
        }
        let graphemes: Vec<Range<usize>> = paragraph_text
            .grapheme_indices(true)
            .map(|(offset, cluster)| offset..offset + cluster.len())
            .collect();
        // Measure every grapheme once, one shaped piece per embedding level.
        let mut advances = vec![0.0f32; graphemes.len()];
        let mut first = 0;
        while first < graphemes.len() {
            let level = bidi.levels[graphemes[first].start];
            let mut last = first;
            while last + 1 < graphemes.len() && bidi.levels[graphemes[last + 1].start] == level {
                last += 1;
            }
            let range = graphemes[first].start..graphemes[last].end;
            let shaped = shape(text, offset(&range, paragraph.start), level.is_rtl());
            advances[first..=last].copy_from_slice(&shaped.advances[..=last - first]);
            first = last + 1;
        }
        let breaks: Vec<usize> = unicode_linebreak::linebreaks(paragraph_text)
            .map(|(offset, _)| offset)
            .collect();
        let mut start = 0;
        while start < graphemes.len() {
            let end = line_end(paragraph_text, &graphemes, &advances, &breaks, start, width);
            let line = graphemes[start].start..graphemes[end - 1].end;
            lines.push(place_line(text, &bidi, paragraph.start, line, width, shape));
            start = end;
        }
    }
    Layout { lines }
}

fn offset(range: &Range<usize>, by: usize) -> Range<usize> {
    range.start + by..range.end + by
}

/// The grapheme index that ends the line starting at `start`: the longest
/// prefix whose width without trailing spaces fits, cut back to the last break
/// opportunity, or to a grapheme when a single word is wider than the line.
fn line_end(
    text: &str,
    graphemes: &[Range<usize>],
    advances: &[f32],
    breaks: &[usize],
    start: usize,
    width: f32,
) -> usize {
    let mut visible = 0.0;
    let mut pending_spaces = 0.0;
    let mut fit = start + 1;
    for index in start..graphemes.len() {
        let space = matches!(&text[graphemes[index].clone()], " " | "\t");
        if space {
            pending_spaces += advances[index];
        } else {
            visible += pending_spaces + advances[index];
            pending_spaces = 0.0;
            if visible > width && index > start {
                break;
            }
        }
        fit = index + 1;
    }
    if fit == graphemes.len() {
        return fit;
    }
    (start + 1..=fit)
        .rev()
        .find(|end| breaks.binary_search(&graphemes[*end].start).is_ok())
        .unwrap_or(fit)
}

fn place_line<P>(
    text: &str,
    bidi: &ParagraphBidiInfo<'_>,
    paragraph_start: usize,
    line: Range<usize>,
    width: f32,
    shape: &mut Shape<P>,
) -> Line<P> {
    let rtl = bidi.paragraph_level.is_rtl();
    let (levels, level_runs) = bidi.visual_runs(line.clone());
    let mut runs = Vec::new();
    let mut clusters = Vec::new();
    let mut x = 0.0;
    for run in level_runs {
        let run_rtl = levels[run.start].is_rtl();
        let whole = offset(&run, paragraph_start);
        let shaped = shape(text, whole.clone(), run_rtl);
        let mut edges: Vec<(Range<usize>, f32)> = text[whole.clone()]
            .grapheme_indices(true)
            .map(|(start, cluster)| start + whole.start..start + whole.start + cluster.len())
            .zip(shaped.advances.iter().copied())
            .collect();
        if run_rtl {
            edges.reverse();
        }
        let mut left = x;
        for (range, advance) in edges {
            clusters.push(Cluster {
                range,
                left,
                right: left + advance,
                rtl: run_rtl,
            });
            left += advance;
        }
        runs.push(Run {
            x,
            payload: shaped.payload,
        });
        x += shaped.width;
    }
    // A right-to-left line is aligned right; trailing spaces hang left of it.
    let shift = if rtl { width - x } else { 0.0 };
    for run in &mut runs {
        run.x += shift;
    }
    for cluster in &mut clusters {
        cluster.left += shift;
        cluster.right += shift;
    }
    Line {
        range: offset(&line, paragraph_start),
        rtl,
        runs,
        clusters,
        empty_x: if rtl { width } else { 0.0 },
    }
}

/// Grapheme advances of a shaped run from glyph positions in any order: each
/// glyph spans to the next glyph on its right, and a ligature's span is shared
/// by the graphemes it covers.
pub fn grapheme_advances(text: &str, glyphs: &[(usize, f32)], width: f32) -> Vec<f32> {
    let graphemes: Vec<Range<usize>> = text
        .grapheme_indices(true)
        .map(|(offset, cluster)| offset..offset + cluster.len())
        .collect();
    let mut advances = vec![0.0f32; graphemes.len()];
    let mut has_glyph = vec![false; graphemes.len()];
    let mut sorted = glyphs.to_vec();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (index, (byte, x)) in sorted.iter().enumerate() {
        let next = sorted.get(index + 1).map_or(width, |glyph| glyph.1);
        let grapheme = graphemes.partition_point(|range| range.end <= *byte);
        if let Some(advance) = advances.get_mut(grapheme) {
            *advance += next - x;
            has_glyph[grapheme] = true;
        }
    }
    let mut first = 0;
    while first < graphemes.len() {
        let mut last = first;
        while last + 1 < graphemes.len() && !has_glyph[last + 1] {
            last += 1;
        }
        let share = advances[first] / (last - first + 1) as f32;
        advances[first..=last].fill(share);
        first = last + 1;
    }
    advances
}

impl<P> Layout<P> {
    /// The line that shows the caret at `offset`. At a soft wrap the offset
    /// ends one line and starts the next, and the affinity picks one.
    pub fn line_for(&self, offset: usize, affinity: Affinity) -> usize {
        let mut found = None;
        for (index, line) in self.lines.iter().enumerate() {
            if line.range.start <= offset && offset <= line.range.end {
                if found.is_some() {
                    return if affinity == Affinity::Upstream {
                        found.unwrap_or(index)
                    } else {
                        index
                    };
                }
                found = Some(index);
            }
        }
        found.unwrap_or(self.lines.len() - 1)
    }

    /// The caret's line and x position.
    pub fn caret(&self, offset: usize, affinity: Affinity) -> (usize, f32) {
        let index = self.line_for(offset, affinity);
        let line = &self.lines[index];
        let after = line.clusters.iter().find(|c| c.range.start == offset);
        let before = line.clusters.iter().find(|c| c.range.end == offset);
        let leading = |c: &Cluster| if c.rtl { c.right } else { c.left };
        let trailing = |c: &Cluster| if c.rtl { c.left } else { c.right };
        let x = match affinity {
            Affinity::Downstream => after.map(leading).or(before.map(trailing)),
            Affinity::Upstream => before.map(trailing).or(after.map(leading)),
        };
        let x = x.unwrap_or(line.empty_x);
        (index, x)
    }

    /// The offset and affinity whose caret is nearest to `x` on `line`.
    pub fn hit(&self, line: usize, x: f32) -> (usize, Affinity) {
        let line = &self.lines[line];
        let (Some(first), Some(last)) = (line.clusters.first(), line.clusters.last()) else {
            return (line.range.start, Affinity::Downstream);
        };
        let cluster = if x < first.left {
            first
        } else {
            line.clusters.iter().find(|c| x < c.right).unwrap_or(last)
        };
        let left_side = x < (cluster.left + cluster.right) / 2.0;
        // The left edge is the start of a left-to-right cluster and the end of
        // a right-to-left one.
        if left_side != cluster.rtl {
            (cluster.range.start, Affinity::Downstream)
        } else {
            (cluster.range.end, Affinity::Upstream)
        }
    }

    /// Caret stops of a line, left to right: both edges of every cluster.
    /// Where a direction changes, two stops share an x position.
    fn stops(&self, line: usize) -> Vec<Stop> {
        let line = &self.lines[line];
        if line.clusters.is_empty() {
            return vec![Stop {
                x: line.empty_x,
                offset: line.range.start,
                affinity: Affinity::Downstream,
                right_edge: false,
            }];
        }
        let mut stops = Vec::new();
        for cluster in &line.clusters {
            let (start, end) = (
                (cluster.range.start, Affinity::Downstream),
                (cluster.range.end, Affinity::Upstream),
            );
            let (at_left, at_right) = if cluster.rtl {
                (end, start)
            } else {
                (start, end)
            };
            stops.push(Stop {
                x: cluster.left,
                offset: at_left.0,
                affinity: at_left.1,
                right_edge: false,
            });
            stops.push(Stop {
                x: cluster.right,
                offset: at_right.0,
                affinity: at_right.1,
                right_edge: true,
            });
        }
        stops.sort_by(|a, b| a.x.total_cmp(&b.x));
        stops
    }

    /// The next stop beyond `x`. Where two stops share a position, the caret
    /// stays with the cluster it just crossed: moving right it takes that
    /// cluster's right edge, moving left its left edge.
    fn step(stops: &[Stop], x: f32, right: bool) -> Option<Stop> {
        let target = if right {
            stops.iter().find(|stop| stop.x > x + 0.01)?.x
        } else {
            stops.iter().rev().find(|stop| stop.x < x - 0.01)?.x
        };
        let at = || {
            stops
                .iter()
                .filter(move |stop| (stop.x - target).abs() < 0.01)
        };
        at().find(|stop| stop.right_edge == right)
            .or_else(|| at().next())
            .copied()
    }

    /// One caret stop to the left or right on screen. Past the end of a line
    /// the caret continues on the line that comes next in that direction.
    pub fn move_visually(
        &self,
        offset: usize,
        affinity: Affinity,
        right: bool,
    ) -> (usize, Affinity) {
        let (index, x) = self.caret(offset, affinity);
        if let Some(stop) = Self::step(&self.stops(index), x, right) {
            return (stop.offset, stop.affinity);
        }
        let forward = right != self.lines[index].rtl;
        let target = if forward {
            Some(index + 1).filter(|i| *i < self.lines.len())
        } else {
            index.checked_sub(1)
        };
        let Some(target) = target else {
            return (offset, affinity);
        };
        let stops = self.stops(target);
        let mut stop = if right {
            stops[0]
        } else {
            stops[stops.len() - 1]
        };
        // A soft wrap is one position: the end of a line and the start of the
        // next share an offset, so one key press moves past it.
        if stop.offset == offset {
            stop = Self::step(&stops, stop.x, right).unwrap_or(stop);
        }
        (stop.offset, stop.affinity)
    }

    /// The caret on the line above or below, nearest to `goal_x`.
    pub fn move_vertically(
        &self,
        offset: usize,
        affinity: Affinity,
        goal_x: f32,
        down: bool,
    ) -> Option<(usize, Affinity)> {
        let (index, _) = self.caret(offset, affinity);
        let target = if down {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        (target < self.lines.len()).then(|| self.hit(target, goal_x))
    }

    /// Highlight spans `(line, left, right)` for a logical byte range.
    pub fn selection_rects(&self, range: &Range<usize>) -> Vec<(usize, f32, f32)> {
        let mut rects: Vec<(usize, f32, f32)> = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            for cluster in &line.clusters {
                if cluster.range.start < range.start || cluster.range.end > range.end {
                    continue;
                }
                match rects.last_mut() {
                    Some(last) if last.0 == index && (last.2 - cluster.left).abs() < 0.5 => {
                        last.2 = cluster.right;
                    }
                    _ => rects.push((index, cluster.left, cluster.right)),
                }
            }
        }
        rects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every grapheme is 10 wide, as if shaped in a monospaced font.
    fn mono(text: &str, range: Range<usize>, _rtl: bool) -> Shaped<()> {
        let count = text[range].graphemes(true).count();
        Shaped {
            advances: vec![10.0; count],
            width: 10.0 * count as f32,
            payload: (),
        }
    }

    fn lines(text: &str, width: f32, direction: BaseDirection) -> Layout<()> {
        layout(text, width, direction, &mut mono)
    }

    fn line_texts<'a>(text: &'a str, layout: &Layout<()>) -> Vec<&'a str> {
        layout
            .lines
            .iter()
            .map(|l| &text[l.range.clone()])
            .collect()
    }

    /// The visual string of a line, left to right.
    fn visual(text: &str, layout: &Layout<()>, line: usize) -> String {
        layout.lines[line]
            .clusters
            .iter()
            .map(|c| &text[c.range.clone()])
            .collect()
    }

    const ARABIC: &str = "هذا نص عربي طويل";

    #[test]
    fn rtl_wraps_in_logical_order_and_aligns_right() {
        let layout = lines(ARABIC, 80.0, BaseDirection::Auto);
        assert_eq!(line_texts(ARABIC, &layout), ["هذا نص ", "عربي ", "طويل"]);
        let first = &layout.lines[0];
        assert!(first.rtl);
        // "هذا" is logically first, so it is the rightmost cluster run.
        assert_eq!(visual(ARABIC, &layout, 0), " صن اذه");
        assert_eq!(first.clusters.last().unwrap().right, 80.0);
    }

    #[test]
    fn mixed_line_reorders_runs() {
        let text = "abc عربي 123 def";
        let layout = lines(text, 400.0, BaseDirection::Ltr);
        assert_eq!(visual(text, &layout, 0), "abc 123 يبرع def");
        let layout = lines(text, 400.0, BaseDirection::Rtl);
        assert_eq!(visual(text, &layout, 0), "def 123 يبرع abc");
        let layout = lines(text, 400.0, BaseDirection::Auto);
        assert!(!layout.lines[0].rtl);
    }

    #[test]
    fn caret_edges_follow_direction() {
        let layout = lines(ARABIC, 400.0, BaseDirection::Auto);
        let width = 10.0 * ARABIC.chars().count() as f32;
        let right = 400.0;
        assert_eq!(layout.caret(0, Affinity::Downstream), (0, right));
        assert_eq!(
            layout.caret(ARABIC.len(), Affinity::Upstream),
            (0, right - width)
        );
        let after_first = "ه".len();
        assert_eq!(
            layout.caret(after_first, Affinity::Downstream),
            (0, right - 10.0)
        );
    }

    #[test]
    fn soft_wrap_offset_has_two_carets() {
        let layout = lines(ARABIC, 80.0, BaseDirection::Auto);
        let boundary = layout.lines[1].range.start;
        assert_eq!(layout.caret(boundary, Affinity::Downstream).0, 1);
        assert_eq!(layout.caret(boundary, Affinity::Upstream).0, 0);
    }

    #[test]
    fn hit_test_round_trips_every_stop() {
        for (text, direction) in [
            (ARABIC, BaseDirection::Auto),
            ("abc עולם 123 def", BaseDirection::Rtl),
            ("ܫܠܳܡܳܐ abc", BaseDirection::Auto),
        ] {
            let layout = lines(text, 400.0, direction);
            for (offset, _) in text.grapheme_indices(true) {
                for affinity in [Affinity::Downstream, Affinity::Upstream] {
                    let (line, x) = layout.caret(offset, affinity);
                    let (hit, hit_affinity) = layout.hit(line, x + 0.1);
                    assert_eq!(layout.caret(hit, hit_affinity).1, x, "{text} {offset}");
                }
            }
        }
    }

    #[test]
    fn pointed_syriac_caret_skips_vowel_points() {
        let text = "ܫܠܳܡܳܐ";
        let layout = lines(text, 400.0, BaseDirection::Auto);
        // Four graphemes: ܫ, ܠܳ, ܡܳ, ܐ.
        assert_eq!(layout.lines[0].clusters.len(), 4);
        let mut offset = 0;
        let mut affinity = Affinity::Downstream;
        let mut stops = vec![offset];
        for _ in 0..4 {
            (offset, affinity) = layout.move_visually(offset, affinity, false);
            stops.push(offset);
        }
        let boundaries: Vec<usize> = text
            .grapheme_indices(true)
            .map(|(o, _)| o)
            .chain([text.len()])
            .collect();
        assert_eq!(stops, boundaries);
    }

    #[test]
    fn arrows_visit_every_position_of_a_mixed_line() {
        let text = "abc עולם 123";
        let layout = lines(text, 400.0, BaseDirection::Ltr);
        let mut offset = 0;
        let mut affinity = Affinity::Downstream;
        let mut xs = vec![layout.caret(offset, affinity).1];
        loop {
            let next = layout.move_visually(offset, affinity, true);
            if next == (offset, affinity) {
                break;
            }
            (offset, affinity) = next;
            xs.push(layout.caret(offset, affinity).1);
        }
        let expected: Vec<f32> = (0..=text.chars().count())
            .map(|i| 10.0 * i as f32)
            .collect();
        assert_eq!(xs, expected);
    }

    #[test]
    fn arrows_at_a_direction_change_stay_with_the_crossed_cluster() {
        let text = "ab עו cd";
        let layout = lines(text, 400.0, BaseDirection::Ltr);
        let walk = |start: (usize, Affinity), right: bool| {
            let mut position = start;
            let mut offsets = vec![position.0];
            loop {
                let next = layout.move_visually(position.0, position.1, right);
                if next == position {
                    return offsets;
                }
                position = next;
                offsets.push(position.0);
            }
        };
        // Visually "ab וע cd". Moving right after the space lands at the end
        // of the space, then inside the Hebrew word; moving left reaches the
        // Hebrew word's logical end (7) from both of its sides.
        assert_eq!(
            walk((0, Affinity::Downstream), true),
            [0, 1, 2, 3, 5, 3, 8, 9, 10]
        );
        assert_eq!(
            walk((10, Affinity::Upstream), false),
            [10, 9, 8, 7, 5, 7, 2, 1, 0]
        );
    }

    #[test]
    fn selection_of_a_logical_range_can_split_visually() {
        let text = "abc עולם def";
        let layout = lines(text, 400.0, BaseDirection::Ltr);
        // From inside "abc" into the middle of the Hebrew word.
        let start = 1;
        let end = "abc עו".len();
        let rects = layout.selection_rects(&(start..end));
        // "bc " is one span; "עו" are the two rightmost Hebrew letters.
        assert_eq!(rects, [(0, 10.0, 40.0), (0, 60.0, 80.0)]);
    }

    #[test]
    fn hard_breaks_and_empty_lines() {
        let text = "abc\n\nעולם";
        let layout = lines(text, 400.0, BaseDirection::Auto);
        assert_eq!(line_texts(text, &layout), ["abc", "", "עולם"]);
        assert!(!layout.lines[1].rtl);
        assert!(layout.lines[2].rtl);
        assert_eq!(layout.caret(4, Affinity::Downstream), (1, 0.0));
    }

    #[test]
    fn long_word_breaks_at_a_grapheme() {
        let text = "abcdefghij";
        let layout = lines(text, 35.0, BaseDirection::Ltr);
        assert_eq!(line_texts(text, &layout), ["abc", "def", "ghi", "j"]);
    }

    #[test]
    fn ligature_span_is_shared() {
        // "لا" shaped as one glyph 20 wide, then a space glyph 5 wide.
        let advances = grapheme_advances("لا ", &[(0, 5.0), (4, 0.0)], 25.0);
        // The space at index 4 sits at x=0 (leftmost in RTL); the ligature
        // covers x 5..25 and is split between its two graphemes.
        assert_eq!(advances, [10.0, 10.0, 5.0]);
    }
}
