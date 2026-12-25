//! A page's own text, as words in the displayed page's pixels. The caller's PDF crate draws them
//! as an invisible layer, so this crate knows no fonts.
use crate::{dimensions, page_text, DjVuPage, PageText};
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

/// A box of the stored page of size `[w, h]` on the displayed page, which is turned
/// counterclockwise.
fn shown([l, t, r, b]: [f64; 4], [w, h]: [f64; 2], rotation: u16) -> [f64; 4] {
    match rotation {
        90 => [t, w - r, b, w - l],
        180 => [w - r, h - b, w - l, h - t],
        270 => [h - b, l, h - t, r],
        _ => [l, t, r, b],
    }
}

/// The words of one row, each over its letters' share of the row's box. A row that stands runs
/// up the stored page, or down it when `down`.
fn words(row: &str, [left, top, right, bottom]: [f64; 4], down: bool) -> Vec<SourceWord> {
    let letters = row.chars().count().max(1) as f64;
    let standing = stands([left, top, right, bottom], row);
    // One word of the other direction does not turn the line. The writer of the layer decides alike.
    let all = row.split_whitespace().count();
    let turned = row.split_whitespace().filter(|word| right_to_left(word));
    let mirrored = turned.count() * 2 > all;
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
        let rect = if standing {
            let height = bottom - top;
            if down {
                [left, top + start * height, right, top + end * height]
            } else {
                [left, bottom - end * height, right, bottom - start * height]
            }
        } else {
            let (start, end) = if mirrored {
                (1.0 - end, 1.0 - start)
            } else {
                (start, end)
            };
            let width = right - left;
            [left + start * width, top, left + end * width, bottom]
        };
        out.push(SourceWord {
            text: part.to_owned(),
            rect,
            space_after: false,
        });
    }
    out
}

/// Degrees counterclockwise at which the line runs on the stored page.
fn angle(words: &[SourceWord], down: bool) -> u16 {
    let long = words.iter().filter(|w| w.text.chars().nth(2).is_some());
    let (all, standing) = long.fold((0, 0), |(all, standing), word| {
        (
            all + 1,
            standing + usize::from(stands(word.rect, &word.text)),
        )
    });
    if standing * 2 <= all {
        return 0;
    }
    let (first, last) = (words[0].rect[1], words[words.len() - 1].rect[1]);
    if first < last || (first == last && down) {
        270
    } else {
        90
    }
}

/// Words and lines are told apart on the stored page, where the text's boxes were made. Each word
/// and the line's direction then turn with the page.
fn lines(page: &PageText, rotation: u16) -> Vec<SourceLine> {
    let size = [f64::from(page.page_width), f64::from(page.page_height)];
    // The box of a standing line does not say whether it runs up or down. Up is usual, but on a page
    // turned by 90 degrees that would show it upside down.
    let down = rotation == 90;
    let mut lines: Vec<Vec<SourceWord>> = Vec::new();
    let mut open = None;
    let mut read = 0;
    for zone in &page.zones {
        let raw = [zone.xmin, zone.ymin, zone.xmax, zone.ymax].map(|v| v as f64);
        let rect = placed(raw, size);
        let same_line = open == Some(zone.line_id);
        if zone.kind == "char" {
            // Letters say nothing of the spaces between them. The page's text does.
            let rest = &page.text[read..];
            let gap = rest.find(zone.text.as_str());
            read += gap.map_or(0, |gap| gap + zone.text.len());
            let letter: String = zone.text.chars().filter(|c| !c.is_control()).collect();
            if letter.trim().is_empty() {
                continue;
            }
            let word = lines.last_mut().and_then(|line| line.last_mut());
            if let Some(word) = word.filter(|_| same_line && gap.is_none_or(|gap| gap == 0)) {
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
        // A zone larger than a line separates its lines with control characters.
        let rows: Vec<&str> = zone
            .text
            .split(|c: char| c.is_control() && c != '\t')
            .filter(|row| !row.trim().is_empty())
            .collect();
        let [left, top, right, bottom] = rect;
        let height = (bottom - top) / rows.len().max(1) as f64;
        for (index, row) in rows.iter().enumerate() {
            let top = top + index as f64 * height;
            let row_box = [left, top, right, (top + height).min(bottom)];
            let words = words(row.trim(), row_box, down);
            match lines.last_mut().filter(|_| same_line && index == 0) {
                Some(line) => {
                    if let Some(previous) = line.last_mut() {
                        previous.space_after = true;
                    }
                    line.extend(words);
                }
                None => lines.push(words),
            }
        }
        if !rows.is_empty() {
            open = Some(zone.line_id);
        }
    }
    lines
        .into_iter()
        .map(|mut words| {
            let angle = match (angle(&words, down) + rotation) % 360 {
                0 => None,
                270 => Some(-90.0),
                turned => Some(f64::from(turned)),
            };
            for word in &mut words {
                word.rect = shown(word.rect, size, rotation);
            }
            SourceLine { words, angle }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextZoneInfo;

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

    #[test]
    fn a_line_without_words_is_split_before_it_turns_with_the_page() {
        let latin = page("old map", &[("line", 1, "old map", [100, 500, 800, 520])]);
        let hebrew = page("אבג דהו", &[("line", 1, "אבג דהו", [100, 500, 800, 520])]);
        for (rotation, angle, left, right) in [
            (
                0,
                None,
                [100.0, 80.0, 400.0, 100.0],
                [500.0, 80.0, 800.0, 100.0],
            ),
            (
                90,
                Some(90.0),
                [80.0, 600.0, 100.0, 900.0],
                [80.0, 200.0, 100.0, 500.0],
            ),
            (
                180,
                Some(180.0),
                [600.0, 500.0, 900.0, 520.0],
                [200.0, 500.0, 500.0, 520.0],
            ),
            (
                270,
                Some(-90.0),
                [500.0, 100.0, 520.0, 400.0],
                [500.0, 500.0, 520.0, 800.0],
            ),
        ] {
            for (page, places) in [(&latin, [left, right]), (&hebrew, [right, left])] {
                let lines = lines(page, rotation);
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].angle, angle, "{rotation}");
                let rects: Vec<_> = lines[0].words.iter().map(|word| word.rect).collect();
                for (rect, place) in rects.iter().flatten().zip(places.iter().flatten()) {
                    assert!((rect - place).abs() < 1e-6, "{rotation}: {rects:?}");
                }
            }
        }
    }

    #[test]
    fn a_paragraph_is_split_into_lines_before_it_turns_with_the_page() {
        let text = "one two\nsix ten";
        let page = page(text, &[("paragraph", 0, text, [0, 0, 700, 200])]);
        for (rotation, first_of_second_line) in [
            (0, [0.0, 500.0, 300.0, 600.0]),
            (90, [500.0, 700.0, 600.0, 1000.0]),
            (180, [700.0, 0.0, 1000.0, 100.0]),
            (270, [0.0, 0.0, 100.0, 300.0]),
        ] {
            let lines = lines(&page, rotation);
            assert_eq!(read_back(&lines), ["one two", "six ten"]);
            for (at, place) in lines[1].words[0].rect.iter().zip(first_of_second_line) {
                assert!((at - place).abs() < 1e-6, "{rotation}: {:?}", lines[1]);
            }
        }
    }

    #[test]
    fn a_standing_line_runs_up_and_reads_upright_on_a_page_turned_on_its_side() {
        let page = page("old map", &[("line", 1, "old map", [500, 100, 520, 450])]);
        for (rotation, angle, first) in [
            (0, Some(90.0), [500.0, 350.0, 520.0, 500.0]),
            (90, None, [150.0, 480.0, 300.0, 500.0]),
            (180, Some(-90.0), [480.0, 100.0, 500.0, 250.0]),
            (270, None, [100.0, 500.0, 250.0, 520.0]),
        ] {
            let lines = lines(&page, rotation);
            assert_eq!(lines[0].angle, angle, "{rotation}");
            for (at, place) in lines[0].words[0].rect.iter().zip(first) {
                assert!((at - place).abs() < 1e-6, "{rotation}: {:?}", lines[0]);
            }
        }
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
    fn a_box_outside_the_page_moves_to_its_edge() {
        let lines = lines(
            &page("far", &[("word", 1, "far", [1200, -50, 1300, -20])]),
            0,
        );
        assert_eq!(lines[0].words[0].rect, [999.0, 599.0, 1000.0, 600.0]);
    }
}
