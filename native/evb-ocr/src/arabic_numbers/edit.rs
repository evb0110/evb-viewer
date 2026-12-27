//! Puts the numbers of the second reading into the text of the first one.
//!
//! A digit changes only when the network clearly sees another value at its
//! place. It keeps its own set of digits, and all other signs stay. A run of
//! digits is filled up when the model missed some digits of a clear number. A new
//! number goes only where one line and one place in it are certain.
use super::{
    is_digit, is_inside, is_letter, numbers::Digit, overlap, Number, Read, Setting, CLEAR,
};
use crate::{BBox, BlockKind, Line, Orientation, StrongDirection, Word};
use std::ops::Range;

/// Word and sign of the page that the Arabic model read.
type Place = (usize, usize);

/// New text for a part of a word.
#[derive(Debug, PartialEq)]
pub(super) struct Change {
    read: usize,
    at: Range<usize>,
    text: String,
    /// The number, when it has more digits than the text had.
    wider: Option<[f64; 4]>,
}

/// What a number does to the text.
#[derive(Debug, PartialEq)]
pub(super) enum Edit {
    /// Other values for digits. Empty when both readings are the same.
    Change(Vec<Change>),
    /// The model saw nothing here.
    Insert,
}

/// The value of a digit and the first digit of its set.
fn value(text: &str) -> Option<(u8, char)> {
    let c = text.chars().next()?;
    ['0', '\u{660}', '\u{6f0}'].into_iter().find_map(|zero| {
        let value = (c as u32).checked_sub(zero as u32)?;
        (value < 10).then_some((value as u8, zero))
    })
}

fn digit(value: u8, zero: char) -> char {
    char::from_u32(zero as u32 + u32::from(value)).unwrap_or(zero)
}

fn middle(b: &[f64; 4]) -> f64 {
    (b[0] + b[2]) / 2.
}

/// What to do with a number, or nothing when it is safer to leave the text.
pub(super) fn plan(number: &Number, reads: &[Read]) -> Option<Edit> {
    let (b, h) = (&number.bbox, number.height);
    let mut digits: Vec<Place> = Vec::new();
    let mut signs = false;
    for (i, read) in reads.iter().enumerate() {
        if overlap(&read.bbox, b, 0) <= -h || overlap(&read.bbox, b, 1) < 0.3 * (b[3] - b[1]) {
            continue;
        }
        for (j, sign) in read.signs.iter().enumerate() {
            let x = middle(&sign.bbox);
            let shared = overlap(&sign.bbox, b, 0);
            if is_letter(&sign.text) {
                if b[0] + 0.1 * h < x && x < b[2] - 0.1 * h || shared > 0.4 * h {
                    return None;
                }
            } else if b[0] <= x && x <= b[2] || shared > 0.4 * (sign.bbox[2] - sign.bbox[0]).max(1.)
            {
                if is_digit(&sign.text) {
                    digits.push((i, j));
                } else {
                    signs = true;
                }
            }
        }
    }
    if digits.is_empty() {
        let sure = match (number.digits.len(), number.setting) {
            (1, Setting::Enclosed) => number.certainty >= CLEAR,
            (1, Setting::Free | Setting::Slash) => number.certainty >= 0.95,
            (1, _) => false,
            _ => number.certainty >= CLEAR,
        };
        // A comma may well stand between two new numbers.
        let one = number.whole && number.commas.is_empty();
        return (!signs && sure && one).then_some(Edit::Insert);
    }
    let changes = if !signs && digits.len() < number.digits.len() {
        vec![fill(number, reads, digits)?]
    } else {
        change(number, reads, digits)?
    };
    Some(Edit::Change(changes))
}

/// New values for today's digits when each of them stands on one digit.
fn change(number: &Number, reads: &[Read], old: Vec<Place>) -> Option<Vec<Change>> {
    let sign = |(i, j): Place| &reads[i].signs[j];
    // The number covers a whole run of digits on one line.
    let covers_runs = old.iter().all(|&(i, j)| {
        [j.checked_sub(1), Some(j + 1)]
            .into_iter()
            .flatten()
            .all(|n| {
                let next = reads[i].signs.get(n);
                next.is_none_or(|s| !is_digit(&s.text)) || old.contains(&(i, n))
            })
    });
    let one_line = old.iter().all(|p| reads[p.0].line == reads[old[0].0].line);
    if !covers_runs || !one_line || old.len() != number.digits.len() {
        return None;
    }
    // A comma that the network sees must be there today.
    let parted = |&at: &usize| {
        let (a, b) = (old[at - 1], old[at]);
        a.0 != b.0 || a.1.abs_diff(b.1) > 1
    };
    if !number.commas.iter().all(parted) {
        return None;
    }
    let across = from_left(old.iter().map(|p| sign(*p).bbox));
    let aligned = across.iter().zip(&number.digits);
    if !aligned
        .into_iter()
        .all(|(b, new)| stands_on(b, new, number.height))
    {
        return None;
    }
    // In a word with letters the boxes of digits can run against their order
    // in the text. A number in one word is written from left to right.
    let one_word = old.iter().all(|p| p.0 == old[0].0);
    if !one_word && !old.iter().map(|p| sign(*p).bbox).eq(across) {
        return None;
    }
    let mut changes = Vec::new();
    for (place, new) in old.into_iter().zip(&number.digits) {
        let sign = sign(place);
        let (was, zero) = value(&sign.text)?;
        if was != new.value {
            // The model is as certain of its wrong digits as of its right
            // ones, so its own certainty cannot decide here.
            if new.certainty < CLEAR {
                return None;
            }
            let at = sign.at?;
            changes.push(Change {
                read: place.0,
                at: at..at + zero.len_utf8(),
                text: digit(new.value, zero).into(),
                wider: None,
            });
        }
    }
    Some(changes)
}

/// The whole number for a run of digits in which the model missed some. Each
/// digit of the run stands on a digit of its own, and the others stand in the
/// same cell.
fn fill(number: &Number, reads: &[Read], old: Vec<Place>) -> Option<Change> {
    let clear = number.digits.iter().all(|d| d.certainty >= CLEAR);
    let apart = matches!(
        number.setting,
        Setting::Free | Setting::Enclosed | Setting::Slash
    );
    if !clear || !apart || !number.whole || !number.commas.is_empty() {
        return None;
    }
    let (read, first) = *old.first()?;
    if !is_inside(&number.bbox, &reads[read].block, number.height) {
        return None;
    }
    let signs = &reads[read].signs;
    let last = first + old.len() - 1;
    let whole = old.iter().copied().eq((first..=last).map(|j| (read, j)))
        && !(first > 0 && is_digit(&signs[first - 1].text))
        && !signs.get(last + 1).is_some_and(|s| is_digit(&s.text));
    if !whole {
        return None;
    }
    let start = signs[first].at?;
    let (_, zero) = value(&signs[first].text)?;
    for (i, sign) in signs[first..=last].iter().enumerate() {
        let joined = sign.at? == start + i * zero.len_utf8();
        if !joined || value(&sign.text)?.1 != zero {
            return None;
        }
    }
    let mut free = number.digits.iter();
    for bbox in from_left(signs[first..=last].iter().map(|s| s.bbox)) {
        // The nearest digit, which no digit before it has taken.
        let nearest = number.digits.iter().min_by(|a, b| {
            let away = |d: &Digit| (middle(&d.bbox) - middle(&bbox)).abs();
            away(a).total_cmp(&away(b))
        })?;
        let own = free.find(|d| d.bbox == nearest.bbox)?;
        if !stands_on(&bbox, own, number.height) {
            return None;
        }
    }
    Some(Change {
        read,
        at: start..start + old.len() * zero.len_utf8(),
        text: number.digits.iter().map(|d| digit(d.value, zero)).collect(),
        wider: Some(number.bbox),
    })
}

fn from_left(boxes: impl Iterator<Item = [f64; 4]>) -> Vec<[f64; 4]> {
    let mut boxes: Vec<_> = boxes.collect();
    boxes.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
    boxes
}

fn stands_on(old: &[f64; 4], new: &Digit, height: f64) -> bool {
    (middle(old) - middle(&new.bbox)).abs() < 0.6 * height || overlap(old, &new.bbox, 0) > 0.
}

/// Writes the changes. No other sign of a word is touched.
pub(super) fn write(lines: &mut [Line], reads: &[Read], mut changes: Vec<&Change>, scale: f64) {
    // From the end of each word, so that the places before a change hold.
    changes.sort_by_key(|c| std::cmp::Reverse(c.at.start));
    for change in changes {
        let Change {
            read,
            at,
            text,
            wider,
        } = change;
        let read = &reads[*read];
        let word = &mut lines[read.line].words[read.word];
        word.cuts = None;
        word.text.replace_range(at.clone(), text);
        if let Some(bbox) = wider {
            word.bbox = union(word.bbox, on_page(bbox, scale));
        }
    }
}

/// The box in the pixels of the whole page.
pub(super) fn on_page(bbox: &[f64; 4], scale: f64) -> BBox {
    let [left, top, right, bottom] = bbox.map(|v| v * scale);
    BBox {
        left: left.floor() as i32,
        top: top.floor() as i32,
        right: right.ceil() as i32,
        bottom: bottom.ceil() as i32,
    }
}

fn shared(a: &BBox, b: &BBox) -> i32 {
    a.bottom.min(b.bottom) - a.top.max(b.top)
}

/// Where a word at `bbox` belongs in the line, when its neighbors on the page
/// are also neighbors in the text. This holds in runs of both directions.
fn place_in(line: &Line, bbox: &BBox) -> Option<usize> {
    let x = |b: &BBox| b.left + b.right;
    let words = || line.words.iter().enumerate().map(|(i, w)| (i, x(&w.bbox)));
    let left = words()
        .filter(|w| w.1 <= x(bbox))
        .max_by_key(|w| w.1)
        .map(|w| w.0);
    let right = words()
        .filter(|w| w.1 > x(bbox))
        .min_by_key(|w| w.1)
        .map(|w| w.0);
    let end = line.words.len();
    match (left, right) {
        (Some(a), Some(b)) => (a.abs_diff(b) == 1).then_some(a.max(b)),
        (Some(a), None) if line.rtl => (a == 0).then_some(0),
        (Some(a), None) => (a + 1 == end).then_some(end),
        (None, Some(b)) if line.rtl => (b + 1 == end).then_some(end),
        (None, Some(b)) => (b == 0).then_some(0),
        (None, None) => None,
    }
}

/// Puts a number that the model did not see into the one line it stands on,
/// or into a line of its own when nothing else stands at its height.
pub(super) fn insert(lines: &mut Vec<Line>, number: &Number, bbox: BBox) {
    let height = bbox.bottom - bbox.top;
    let is_on_a_word = lines.iter().flat_map(|l| &l.words).any(|w| {
        let across = w.bbox.right.min(bbox.right) - w.bbox.left.max(bbox.left);
        10 * across > 2 * height && 10 * shared(&w.bbox, &bbox) > 3 * height
    });
    if is_on_a_word || lines.iter().any(|l| l.orientation != Orientation::PageUp) {
        return;
    }
    let word = |language: String| Word {
        text: {
            let zero = if language == "fas" {
                '\u{6f0}'
            } else {
                '\u{660}'
            };
            let digits = number.digits.iter();
            digits.map(|d| digit(d.value, zero)).collect()
        },
        bbox,
        confidence: (number.certainty * 100.) as u8,
        direction: StrongDirection::Neutral,
        language,
        spaces_before: 1,
        characters: Vec::new(),
        cuts: None,
    };
    let level: Vec<usize> = (0..lines.len())
        .filter(|&i| shared(&lines[i].bbox, &bbox) > 0)
        .collect();
    let mut near = level.iter().copied().filter(|&i| {
        let b = &lines[i].bbox;
        b.left - bbox.right < 3 * height && bbox.left - b.right < 3 * height
    });
    if let Some(i) = near.next() {
        // Two lines or cells fit, the number stands between two lines, or the
        // line is in another cell than the number.
        let place = |b: &BBox| [b.left, b.top, b.right, b.bottom].map(f64::from);
        if near.next().is_some()
            || 2 * shared(&lines[i].bbox, &bbox) <= height
            || !is_inside(
                &place(&bbox),
                &place(&lines[i].block_bbox),
                f64::from(height),
            )
        {
            return;
        }
        let line = &mut lines[i];
        let Some(at) = place_in(line, &bbox) else {
            return;
        };
        line.bbox = union(line.bbox, bbox);
        line.paragraph_bbox = union(line.paragraph_bbox, bbox);
        line.block_bbox = union(line.block_bbox, bbox);
        let language = line.words[0].language.clone();
        line.words.insert(at, word(language));
        return;
    }
    // Another cell or column stands at this height, so the order is open.
    // A line can be empty: the model saw a line there but read no sign.
    let first = lines.iter().flat_map(|l| &l.words).next();
    let (true, Some(first)) = (level.is_empty(), first) else {
        return;
    };
    let language = first.language.clone();
    let new = |value: fn(&Line) -> usize| lines.iter().map(value).max().unwrap_or(0) + 1;
    let line = Line {
        kind: BlockKind::FlowingText,
        orientation: Orientation::PageUp,
        letter_height: height as f32,
        block_bbox: bbox,
        paragraph_bbox: bbox,
        block: new(|l| l.block),
        paragraph: new(|l| l.paragraph),
        bbox,
        baseline: Some([bbox.left, bbox.bottom, bbox.right, bbox.bottom]),
        rtl: true,
        words: vec![word(language)],
    };
    let at = (0..lines.len())
        .find(|&i| {
            (i == 0 || lines[i - 1].block != lines[i].block)
                && lines[i].block_bbox.top >= bbox.bottom
        })
        .unwrap_or(lines.len());
    lines.insert(at, line);
}

fn union(a: BBox, b: BBox) -> BBox {
    BBox {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}
