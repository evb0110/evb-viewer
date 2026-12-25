//! A page's own text, as words in the displayed page's pixels. The caller's PDF crate draws them
//! as an invisible layer, so this crate knows no fonts.
use crate::{dimensions, page_text, DjVuPage, PageText, TextZoneInfo};
use serde::{Deserialize, Serialize};

/// Zones read from one page. A page that reaches it is reported as damaged.
const MAX_ZONES: usize = 200_000;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SourceText {
    /// The displayed page, in pixels.
    pub size: [f64; 2],
    pub lines: Vec<SourceLine>,
    /// The page holds text that could not be read.
    pub damaged: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SourceLine {
    pub words: Vec<SourceWord>,
    /// Degrees counterclockwise, for a line that does not run from left to right.
    pub angle: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SourceWord {
    pub text: String,
    /// `[left, top, right, bottom]`, from the top left of the displayed page.
    pub rect: [f64; 4],
    pub space_after: bool,
}

/// A page's text drawn by the caller: a content stream that leaves the graphics state as it was,
/// and the fonts it names.
pub struct DrawnText {
    pub content: Vec<u8>,
    pub fonts: Vec<DrawnFont>,
}

pub struct DrawnFont {
    pub name: Vec<u8>,
    /// Fonts with one key are the same font, which the PDF then holds once.
    pub key: Vec<u8>,
    pub objects: lopdf::Document,
    pub root: lopdf::ObjectId,
}

/// Draws a page's words on a page of this size in points. `None` when they cannot be drawn.
pub type DrawText = fn(&SourceText, [f32; 2]) -> Option<DrawnText>;

pub(super) fn read(page: &DjVuPage) -> SourceText {
    let (width, height, rotation) = dimensions(page);
    let mut text = match page_text(page, MAX_ZONES) {
        Ok(text) => SourceText {
            damaged: text.zones.len() >= MAX_ZONES
                || (text.zones.is_empty() && !text.text.trim().is_empty()),
            lines: lines(&text, rotation),
            ..Default::default()
        },
        // Damaged text does not prevent a visual export, but still warrants a warning.
        Err(_) => SourceText {
            damaged: true,
            ..Default::default()
        },
    };
    text.size = [width as f64, height as f64];
    text
}

/// Letters of the scripts written from right to left.
fn right_to_left(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(u32::from(c),
            0x590..=0x8FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFE | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
    })
}

/// A box of several letters that is clearly taller than wide holds text that runs up or down.
fn stands([left, top, right, bottom]: [f64; 4], text: &str) -> bool {
    text.chars().nth(2).is_some() && bottom - top > 1.5 * (right - left)
}

/// The zone's box on the page as it is stored, from its top left and kept inside it.
fn placed([l, b, r, t]: [f64; 4], [w, h]: [f64; 2]) -> [f64; 4] {
    let inside = |low: f64, high: f64, size: f64| {
        let low = low.clamp(0.0, (size - 1.0).max(0.0));
        (low, high.clamp(low + 1.0, size.max(low + 1.0)))
    };
    let ((left, right), (top, bottom)) = (inside(l, r, w), inside(h - t, h - b, h));
    [left, top, right, bottom]
}

/// A box on a page of size `[w, h]` after the page is turned counterclockwise.
fn turned([l, t, r, b]: [f64; 4], [w, h]: [f64; 2], rotation: u16) -> [f64; 4] {
    match rotation {
        90 => [t, w - r, b, w - l],
        180 => [w - r, h - b, w - l, h - t],
        270 => [h - b, l, h - t, r],
        _ => [l, t, r, b],
    }
}

fn turned_size([w, h]: [f64; 2], rotation: u16) -> [f64; 2] {
    if rotation % 180 == 90 {
        [h, w]
    } else {
        [w, h]
    }
}

/// The words of one row that reads upright, each over its letters' share of the row's box.
fn words(row: &str, [left, top, right, bottom]: [f64; 4]) -> Vec<SourceWord> {
    let letters = row.chars().count().max(1) as f64;
    // One word of the other direction does not turn the line. The writer of the layer decides alike.
    let all = row.split_whitespace().count();
    let rtl = row.split_whitespace().filter(|word| right_to_left(word));
    let mirrored = rtl.count() * 2 > all;
    let mut out: Vec<SourceWord> = Vec::new();
    let mut at = 0;
    for part in row.split(char::is_whitespace) {
        let start = at as f64 / letters;
        at += part.chars().count();
        let end = at as f64 / letters;
        at += 1;
        if part.is_empty() {
            continue;
        }
        if let Some(previous) = out.last_mut() {
            previous.space_after = true;
        }
        let (start, end) = if mirrored {
            (1.0 - end, 1.0 - start)
        } else {
            (start, end)
        };
        let width = right - left;
        out.push(SourceWord {
            text: part.to_owned(),
            rect: [left + start * width, top, left + end * width, bottom],
            space_after: false,
        });
    }
    out
}

/// A zone larger than a line separates its lines with control characters.
fn rows(text: &str) -> Vec<&str> {
    text.split(|c: char| c.is_control() && c != '\t')
        .map(str::trim)
        .filter(|row| !row.is_empty())
        .collect()
}

/// Words and letters are parts of a line. Any other zone stands alone.
fn in_line(zone: &TextZoneInfo) -> bool {
    matches!(zone.kind, "word" | "char")
}

/// The page as it is stored, and how far it is turned counterclockwise for display.
#[derive(Clone, Copy)]
struct Stored {
    size: [f64; 2],
    rotation: u16,
    /// The page holds right-to-left text.
    rtl: bool,
}

impl Stored {
    /// The turn after which text that runs at `angle` on the displayed page reads upright.
    fn upright(self, angle: u16) -> u16 {
        (self.rotation + 360 - angle) % 360
    }

    /// The zone's box on the page turned so that text at `angle` reads upright.
    fn rect(self, zone: &TextZoneInfo, angle: u16) -> [f64; 4] {
        let raw = [zone.xmin, zone.ymin, zone.xmax, zone.ymax].map(|v| v as f64);
        turned(placed(raw, self.size), self.size, self.upright(angle))
    }

    /// Whether the text runs from right to left. `None`: it does not tell. Numbers follow the text
    /// around them, so they tell only on a page without right-to-left text.
    fn direction(self, text: &str) -> Option<bool> {
        if text.chars().any(char::is_alphabetic) {
            Some(right_to_left(text))
        } else {
            (!self.rtl && text.chars().any(char::is_numeric)).then_some(false)
        }
    }

    /// How often the next word or letter of the line stands where it would if the line ran at 0,
    /// 90, 180 or 270 degrees counterclockwise on the displayed page. Only neighbours that run in
    /// one direction count: where the direction changes, their places say nothing of the page.
    fn votes(self, line: &[TextZoneInfo]) -> [usize; 4] {
        let parts: Vec<_> = line
            .iter()
            .filter(|zone| in_line(zone))
            .filter_map(|zone| {
                let rtl = self.direction(&zone.text)?;
                let [left, top, right, bottom] = self.rect(zone, 0);
                Some((rtl, [(left + right) / 2.0, (top + bottom) / 2.0]))
            })
            .collect();
        let mut votes = [0; 4];
        for (one, next) in parts.iter().zip(parts.iter().skip(1)) {
            let rtl = one.0;
            if rtl != next.0 {
                continue;
            }
            let (right, down) = (next.1[0] - one.1[0], next.1[1] - one.1[1]);
            if right == 0.0 && down == 0.0 {
                continue;
            }
            let quarter = match (right.abs() >= down.abs(), right > 0.0, down > 0.0) {
                (true, true, _) => 0,
                (true, false, _) => 2,
                (false, _, false) => 1,
                (false, _, true) => 3,
            };
            votes[(quarter + if rtl { 2 } else { 0 }) % 4] += 1;
        }
        votes
    }

    /// The angle most of the votes are for.
    fn decided(self, votes: [usize; 4]) -> Option<u16> {
        let all: usize = votes.iter().sum();
        let quarter = votes.iter().position(|&votes| votes * 2 > all)?;
        // Right-to-left text saved in the order it is seen looks turned by 180 degrees. Only a page
        // that is itself turned over makes such text likely.
        Some(match quarter as u16 * 90 {
            180 if self.rotation != 180 => 0,
            angle => angle,
        })
    }

    /// Whether most boxes of the line stand on the page turned so that text at `angle` reads
    /// upright. `None`: no box tells.
    fn stands(self, line: &[TextZoneInfo], angle: u16) -> Option<bool> {
        let (mut all, mut standing) = (0, 0);
        for zone in line {
            if let [row] = rows(&zone.text)[..] {
                if row.chars().nth(2).is_some() {
                    all += 1;
                    standing += usize::from(stands(self.rect(zone, angle), row));
                }
            }
        }
        (all > 0).then_some(standing * 2 > all)
    }

    /// The angle of the page's text on the displayed page: as its words and letters follow each
    /// other. A page without this evidence reads upright, unless the lines' boxes rule that out.
    fn page_angle(self, groups: &[&[TextZoneInfo]]) -> u16 {
        let mut votes = [0; 4];
        for line in groups {
            for (sum, votes) in votes.iter_mut().zip(self.votes(line)) {
                *sum += votes;
            }
        }
        if let Some(angle) = self.decided(votes) {
            return angle;
        }
        let shapes: Vec<bool> = groups
            .iter()
            .filter_map(|line| self.stands(line, 0))
            .collect();
        if shapes.iter().filter(|&&stands| stands).count() * 2 <= shapes.len() {
            0
        } else if self.rotation % 180 == 90 {
            // The text is upright on the stored page.
            self.rotation
        } else {
            90
        }
    }

    fn line_angle(self, line: &[TextZoneInfo], page: u16) -> u16 {
        if let Some(angle) = self.decided(self.votes(line)) {
            angle
        } else if self.stands(line, page) != Some(true) {
            page
        } else if page % 180 == 90 {
            0
        } else {
            // Such a line usually runs up the page.
            page + 90
        }
    }
}

/// Each line is split into words while it is turned upright. Its words then turn to their places on
/// the displayed page.
fn lines(page: &PageText, rotation: u16) -> Vec<SourceLine> {
    let stored = Stored {
        size: [f64::from(page.page_width), f64::from(page.page_height)],
        rotation,
        rtl: right_to_left(&page.text),
    };
    let groups: Vec<&[TextZoneInfo]> = page
        .zones
        .chunk_by(|a, b| a.line_id == b.line_id && in_line(a) && in_line(b))
        .collect();
    let page_angle = stored.page_angle(&groups);
    let mut read = 0;
    let mut out = Vec::new();
    for group in groups {
        let angle = stored.line_angle(group, page_angle);
        let size = turned_size(stored.size, stored.upright(angle));
        for mut words in upright_lines(group, &page.text, &mut read, |zone| {
            stored.rect(zone, angle)
        }) {
            for word in &mut words {
                word.rect = turned(word.rect, size, angle);
            }
            out.push(SourceLine {
                words,
                angle: match angle {
                    0 => None,
                    270 => Some(-90.0),
                    angle => Some(f64::from(angle)),
                },
            });
        }
    }
    out
}

/// The lines of one group of zones, on the page turned so that they read upright. `read` is how far
/// the zones have come in the page's `text`.
fn upright_lines(
    group: &[TextZoneInfo],
    text: &str,
    read: &mut usize,
    place: impl Fn(&TextZoneInfo) -> [f64; 4],
) -> Vec<Vec<SourceWord>> {
    let mut lines: Vec<Vec<SourceWord>> = Vec::new();
    for zone in group {
        let rect = place(zone);
        // Every zone takes its part of the page's text, or later letters would be found in it.
        let gap = text[*read..].find(zone.text.as_str());
        *read += gap.map_or(0, |gap| gap + zone.text.len());
        if zone.kind == "char" {
            // Letters say nothing of the spaces between them. The page's text does.
            let letter: String = zone.text.chars().filter(|c| !c.is_control()).collect();
            if letter.trim().is_empty() {
                continue;
            }
            let word = lines.last_mut().and_then(|line| line.last_mut());
            if let Some(word) = word.filter(|_| gap.is_none_or(|gap| gap == 0)) {
                word.text.push_str(letter.trim());
                let [l, t, r, b] = word.rect;
                word.rect = [
                    l.min(rect[0]),
                    t.min(rect[1]),
                    r.max(rect[2]),
                    b.max(rect[3]),
                ];
                continue;
            }
        }
        let rows = rows(&zone.text);
        let [left, top, right, bottom] = rect;
        let height = (bottom - top) / rows.len().max(1) as f64;
        for (index, row) in rows.into_iter().enumerate() {
            let top = top + index as f64 * height;
            let words = words(row, [left, top, right, (top + height).min(bottom)]);
            match lines.last_mut().filter(|_| index == 0) {
                Some(line) => {
                    if let Some(previous) = line.last_mut() {
                        previous.space_after = true;
                    }
                    line.extend(words);
                }
                None => lines.push(words),
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str, zones: &[(&'static str, usize, &str, [i64; 4])]) -> PageText {
        PageText {
            text: text.into(),
            page_width: 1000,
            page_height: 600,
            zones: zones
                .iter()
                .map(
                    |&(kind, line_id, text, [xmin, ymin, xmax, ymax])| TextZoneInfo {
                        kind,
                        line_id,
                        text: text.into(),
                        xmin,
                        ymin,
                        xmax,
                        ymax,
                    },
                )
                .collect(),
        }
    }

    fn read_back(lines: &[SourceLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.words
                    .iter()
                    .map(|word| format!("{}{}", word.text, if word.space_after { " " } else { "" }))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn words_keep_their_lines_and_their_places_on_a_turned_page() {
        let page = page(
            "old maps\nend",
            &[
                ("word", 1, "old", [100, 500, 160, 520]),
                ("word", 1, "maps", [180, 500, 260, 520]),
                ("word", 2, "end", [100, 440, 160, 460]),
            ],
        );
        for (rotation, rect) in [
            (0, [100.0, 80.0, 160.0, 100.0]),
            (90, [80.0, 840.0, 100.0, 900.0]),
            (180, [840.0, 500.0, 900.0, 520.0]),
            (270, [500.0, 100.0, 520.0, 160.0]),
        ] {
            let lines = lines(&page, rotation);
            assert_eq!(read_back(&lines), ["old maps", "end"]);
            assert_eq!(lines[0].words[0].rect, rect, "{rotation}");
            assert_eq!(
                lines[0].angle,
                match rotation {
                    90 => Some(90.0),
                    180 => Some(180.0),
                    270 => Some(-90.0),
                    _ => None,
                },
                "{rotation}"
            );
        }
    }

    const ROTATIONS: [u16; 4] = [0, 90, 180, 270];

    /// The stored box, from the bottom left, of a box on the displayed page.
    fn stored(rect: [i64; 4], rotation: u16) -> [i64; 4] {
        let size = turned_size([1000.0, 600.0], rotation);
        let [l, t, r, b] = turned(rect.map(|v| v as f64), size, (360 - rotation) % 360);
        [l, 600.0 - b, r, 600.0 - t].map(|v| v as i64)
    }

    fn assert_places(line: &SourceLine, places: &[[f64; 4]], case: &str) {
        let rects: Vec<_> = line.words.iter().map(|word| word.rect).collect();
        assert_eq!(rects.len(), places.len(), "{case}");
        for (at, place) in rects.iter().flatten().zip(places.iter().flatten()) {
            assert!((at - place).abs() < 1e-6, "{case}: {rects:?}");
        }
    }

    fn angle_of(rotation: u16) -> Option<f64> {
        match rotation {
            90 => Some(90.0),
            180 => Some(180.0),
            270 => Some(-90.0),
            _ => None,
        }
    }

    #[test]
    fn text_upright_on_the_displayed_page_stays_upright() {
        let (left, right) = ([100, 80, 250, 100], [300, 80, 450, 100]);
        let (whole, below) = ([100, 80, 450, 100], [100, 200, 450, 220]);
        let [on_left, on_right] = [left, right].map(|rect| rect.map(|v| v as f64));
        let lower = |[l, _, r, _]: [f64; 4]| [l, 200.0, r, 220.0];
        for rotation in ROTATIONS {
            for (one, two, boxes, places) in [
                ("old", "map", [left, right], [on_left, on_right]),
                ("אבג", "דהו", [right, left], [on_right, on_left]),
            ] {
                let row = format!("{one} {two}");
                let case = format!("{row} {rotation}");
                // Boxes for the words, and a line below that has none.
                let with_words = lines(
                    &page(
                        &format!("{row}\n{row}"),
                        &[
                            ("word", 1, one, stored(boxes[0], rotation)),
                            ("word", 1, two, stored(boxes[1], rotation)),
                            ("line", 2, row.as_str(), stored(below, rotation)),
                        ],
                    ),
                    rotation,
                );
                assert_eq!(read_back(&with_words), [row.as_str(), row.as_str()]);
                assert!(with_words.iter().all(|line| line.angle.is_none()), "{case}");
                assert_places(&with_words[0], &places, &case);
                assert_places(&with_words[1], &places.map(lower), &case);
                // No boxes for words on the whole page.
                let alone = lines(
                    &page(&row, &[("line", 1, row.as_str(), stored(whole, rotation))]),
                    rotation,
                );
                assert_eq!(alone[0].angle, None, "{case}");
                assert_places(&alone[0], &places, &case);
            }
        }
    }

    #[test]
    fn the_places_of_the_words_overrule_the_turn_of_the_page() {
        let (left, right) = ([100, 500, 400, 520], [500, 500, 800, 520]);
        let raw_paragraph = [0, 0, 700, 200];
        for (rotation, on_left, on_right, second_row_left, second_row_right) in [
            (
                0,
                [100.0, 80.0, 400.0, 100.0],
                [500.0, 80.0, 800.0, 100.0],
                [0.0, 500.0, 300.0, 600.0],
                [400.0, 500.0, 700.0, 600.0],
            ),
            (
                90,
                [80.0, 600.0, 100.0, 900.0],
                [80.0, 200.0, 100.0, 500.0],
                [500.0, 700.0, 600.0, 1000.0],
                [500.0, 300.0, 600.0, 600.0],
            ),
            (
                180,
                [600.0, 500.0, 900.0, 520.0],
                [200.0, 500.0, 500.0, 520.0],
                [700.0, 0.0, 1000.0, 100.0],
                [300.0, 0.0, 600.0, 100.0],
            ),
            (
                270,
                [500.0, 100.0, 520.0, 400.0],
                [500.0, 500.0, 520.0, 800.0],
                [0.0, 0.0, 100.0, 300.0],
                [0.0, 400.0, 100.0, 700.0],
            ),
        ] {
            for (one, two, boxes, places, second_row) in [
                (
                    "old",
                    "map",
                    [left, right],
                    [on_left, on_right],
                    [second_row_left, second_row_right],
                ),
                (
                    "אבג",
                    "דהו",
                    [right, left],
                    [on_right, on_left],
                    [second_row_right, second_row_left],
                ),
            ] {
                let row = format!("{one} {two}");
                let rows = format!("{row}\n{row}");
                let case = format!("{row} {rotation}");
                let lines = lines(
                    &page(
                        &format!("{row}\n{row}\n{rows}"),
                        &[
                            ("word", 1, one, boxes[0]),
                            ("word", 1, two, boxes[1]),
                            // Neither has boxes for its words, so both follow the page.
                            ("line", 2, row.as_str(), [100, 500, 800, 520]),
                            ("paragraph", 2, rows.as_str(), raw_paragraph),
                        ],
                    ),
                    rotation,
                );
                assert_eq!(read_back(&lines), [row.as_str(); 4]);
                for line in &lines {
                    assert_eq!(line.angle, angle_of(rotation), "{case}");
                }
                assert_places(&lines[0], &places, &case);
                assert_places(&lines[1], &places, &case);
                assert_places(&lines[3], &second_row, &case);
            }
        }
    }

    #[test]
    fn the_places_of_the_letters_overrule_the_turn_of_the_page() {
        for (text, places) in [("abc", [0, 20, 40]), ("אבג", [40, 20, 0])] {
            let letters: Vec<String> = text.chars().map(String::from).collect();
            let zones: Vec<_> = letters
                .iter()
                .zip(places)
                .map(|(letter, x)| ("char", 1, letter.as_str(), [x, 0, x + 20, 20]))
                .collect();
            for rotation in ROTATIONS {
                let lines = lines(&page(text, &zones), rotation);
                assert_eq!(read_back(&lines), [text]);
                assert_eq!(lines[0].angle, angle_of(rotation), "{text} {rotation}");
            }
        }
    }

    #[test]
    fn a_paragraph_without_lines_is_split_along_the_displayed_page() {
        let (left, right) = ([0.0, 100.0, 240.0, 200.0], [320.0, 100.0, 560.0, 200.0]);
        for rotation in ROTATIONS {
            for (row, places) in [("old map", [left, right]), ("אבג דהו", [right, left])] {
                let text = format!("{row}\n{row}");
                let rect = stored([0, 0, 560, 200], rotation);
                let page = page(&text, &[("paragraph", 0, text.as_str(), rect)]);
                let lines = lines(&page, rotation);
                let case = format!("{row} {rotation}");
                assert_eq!(read_back(&lines), [row, row]);
                assert_eq!(lines[1].angle, None, "{case}");
                assert_places(&lines[1], &places, &case);
            }
        }
    }

    #[test]
    fn a_standing_line_runs_up_unless_the_stored_page_shows_it_upright() {
        for (rotation, angle, first) in [
            (0, 90.0, [500.0, 350.0, 520.0, 500.0]),
            (90, 90.0, [500.0, 350.0, 520.0, 500.0]),
            (180, 90.0, [500.0, 350.0, 520.0, 500.0]),
            (270, -90.0, [500.0, 150.0, 520.0, 300.0]),
        ] {
            let rect = stored([500, 150, 520, 500], rotation);
            let lines = lines(&page("old map", &[("line", 1, "old map", rect)]), rotation);
            assert_eq!(lines[0].angle, Some(angle), "{rotation}");
            assert_places(
                &lines[0],
                &[first, lines[0].words[1].rect],
                &rotation.to_string(),
            );
        }
        // One such line in the margin of a page that reads upright.
        for rotation in ROTATIONS {
            let page = page(
                "old maps\nin the margin",
                &[
                    ("word", 1, "old", stored([100, 80, 160, 100], rotation)),
                    ("word", 1, "maps", stored([180, 80, 260, 100], rotation)),
                    (
                        "line",
                        2,
                        "in the margin",
                        stored([20, 100, 40, 500], rotation),
                    ),
                ],
            );
            let angles: Vec<_> = lines(&page, rotation).iter().map(|l| l.angle).collect();
            assert_eq!(angles, [None, Some(90.0)], "{rotation}");
        }
    }

    #[test]
    fn numbers_in_right_to_left_text_do_not_turn_the_page() {
        for rotation in ROTATIONS {
            for texts in [
                &["אבג", "12"][..],
                &["אבג", "12", "34"],
                &["12", "אבג", "ab"],
                &["سلام", "١٢"],
            ] {
                // Each word stands to the left of the one before it, and a row of numbers below too.
                let place = |at: usize, top: i64| {
                    let left = 400 - 150 * at as i64;
                    stored([left, top, left + 100, top + 20], rotation)
                };
                let mut zones: Vec<_> = texts
                    .iter()
                    .enumerate()
                    .map(|(at, &text)| ("word", 1, text, place(at, 80)))
                    .collect();
                zones.push(("word", 2, "56", place(0, 200)));
                zones.push(("word", 2, "78", place(1, 200)));
                let page = page(&format!("{}\n56 78", texts.join(" ")), &zones);
                let angles: Vec<_> = lines(&page, rotation).iter().map(|l| l.angle).collect();
                assert_eq!(angles, [None, None], "{texts:?} {rotation}");
            }
        }
    }

    #[test]
    fn numbers_alone_show_how_the_page_runs() {
        let page = page(
            "12 34",
            &[
                ("word", 1, "12", [100, 500, 160, 520]),
                ("word", 1, "34", [180, 500, 240, 520]),
            ],
        );
        for rotation in ROTATIONS {
            assert_eq!(lines(&page, rotation)[0].angle, angle_of(rotation));
        }
    }

    #[test]
    fn hebrew_saved_in_the_order_it_is_seen_is_not_upside_down() {
        let page = page(
            "דהו אבג",
            &[
                ("word", 1, "דהו", [100, 500, 160, 520]),
                ("word", 1, "אבג", [180, 500, 240, 520]),
            ],
        );
        assert_eq!(lines(&page, 0)[0].angle, None);
    }

    #[test]
    fn two_paragraphs_do_not_share_a_line() {
        let page = page(
            "one\ntwo",
            &[
                ("paragraph", 0, "one", [0, 400, 100, 420]),
                ("paragraph", 0, "two", [0, 300, 100, 320]),
            ],
        );
        assert_eq!(read_back(&lines(&page, 0)), ["one", "two"]);
    }

    #[test]
    fn a_line_without_words_shares_its_box_among_its_words() {
        let left = lines(&page("ab cd", &[("line", 1, "ab cd", [0, 0, 500, 100])]), 0);
        assert_eq!(left[0].words[0].rect, [0.0, 500.0, 200.0, 600.0]);
        assert_eq!(left[0].words[1].rect, [300.0, 500.0, 500.0, 600.0]);
        // The first word of right-to-left text is the right one, and its letters keep their order.
        let right = lines(&page("אב גד", &[("line", 1, "אב גד", [0, 0, 500, 100])]), 0);
        assert_eq!(read_back(&right), ["אב גד"]);
        assert_eq!(right[0].words[0].rect, [300.0, 500.0, 500.0, 600.0]);
    }

    #[test]
    fn a_line_runs_in_the_direction_of_most_of_its_words() {
        let places = |row: &str| -> Vec<(String, f64)> {
            let lines = lines(&page(row, &[("line", 1, row, [0, 0, 800, 100])]), 0);
            assert_eq!(read_back(&lines), [row]);
            let words = lines[0].words.iter();
            words
                .map(|word| (word.text.clone(), word.rect[0]))
                .collect()
        };
        let at = |word: &str, left: f64| (word.to_owned(), left);
        assert_eq!(
            places("ab אב cd"),
            [at("ab", 0.0), at("אב", 300.0), at("cd", 600.0)]
        );
        assert_eq!(
            places("אב ab גד"),
            [at("אב", 600.0), at("ab", 300.0), at("גד", 0.0)]
        );
    }

    #[test]
    fn letters_become_words_and_a_paragraph_becomes_lines() {
        let letters = page(
            "ab c",
            &[
                ("char", 1, "a", [0, 0, 10, 10]),
                ("char", 1, "b", [10, 0, 20, 12]),
                ("char", 1, "c", [30, 0, 40, 10]),
            ],
        );
        let letters = lines(&letters, 0);
        assert_eq!(read_back(&letters), ["ab c"]);
        assert_eq!(letters[0].words[0].rect, [0.0, 588.0, 20.0, 600.0]);
        let paragraph = page(
            "one two\nthree",
            &[("paragraph", 0, "one two\nthree", [0, 0, 700, 200])],
        );
        let paragraph = lines(&paragraph, 0);
        assert_eq!(read_back(&paragraph), ["one two", "three"]);
        assert_eq!(paragraph[1].words[0].rect, [0.0, 500.0, 700.0, 600.0]);
    }

    #[test]
    fn letters_after_other_zones_keep_their_own_spaces() {
        for kind in ["word", "line", "paragraph"] {
            let page = page(
                "ab\na b\nab\na b",
                &[
                    (kind, 1, "ab", [0, 300, 20, 310]),
                    ("char", 2, "a", [0, 200, 10, 210]),
                    ("char", 2, "b", [20, 200, 30, 210]),
                    (kind, 3, "ab", [0, 100, 20, 110]),
                    ("char", 4, "a", [0, 0, 10, 10]),
                    ("char", 4, "b", [20, 0, 30, 10]),
                ],
            );
            let lines = lines(&page, 0);
            assert_eq!(read_back(&lines), ["ab", "a b", "ab", "a b"], "{kind}");
        }
    }

    #[test]
    fn a_box_outside_the_page_moves_to_its_edge() {
        let lines = lines(
            &page("far", &[("word", 1, "far", [1200, -50, 1300, -20])]),
            0,
        );
        assert_eq!(lines[0].words[0].rect, [999.0, 599.0, 1000.0, 600.0]);
    }
}
