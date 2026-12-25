//! Second reading of the Arabic-Indic digits on an Arabic page.
//!
//! The Arabic model often reads digits as letters or as other digits. A small
//! network looks at the shapes of the page and finds the numbers again. What it
//! finds may take the place of digits and signs only. A letter that the model
//! read is never changed or removed.
mod numbers;
mod shapes;

use crate::{BBox, BlockKind, Character, Line, StrongDirection, Word};
use numbers::{Number, Setting};

/// Widest page the network works on. Its sizes fit about 200 dpi.
const PAGE_WIDTH: usize = 1700;

/// A page with fewer well read Arabic words is left alone.
const ARABIC_WORDS: usize = 8;
/// On a page with a few words only, a number has to be very clear.
const FEW_ARABIC_WORDS: usize = 4;
/// Share of the well read Arabic words in all words.
const ARABIC_SHARE: f64 = 0.3;
const FEW_ARABIC_SHARE: f64 = 0.5;
const WEAK_ARABIC_SHARE: f64 = 0.1;
const VERY_CLEAR: f64 = 0.97;
const CLEAR: f64 = 0.9;

/// The signs of one word as the Arabic model read them.
pub(crate) struct Reading {
    pub line: usize,
    pub word: usize,
    pub signs: Vec<Character>,
}

struct Seen {
    text: String,
    bbox: [f64; 4],
}

struct Read {
    line: usize,
    word: usize,
    bbox: [f64; 4],
    confidence: u8,
    signs: Vec<Seen>,
    arabic: usize,
    letters: usize,
}

struct Found {
    number: Number,
    /// Word and sign of the digits it replaces.
    digits: Vec<(usize, usize)>,
}

fn is_digit(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '0'..='9' | '\u{660}'..='\u{669}' | '\u{6f0}'..='\u{6f9}'))
}

fn is_letter(text: &str) -> bool {
    text.chars().any(|c| {
        c.is_alphabetic()
            || matches!(c, '\u{300}'..='\u{36f}' | '\u{610}'..='\u{61a}' | '\u{64b}'..='\u{65f}' | '\u{6d6}'..='\u{6ed}')
    })
}

fn is_bidi_mark(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}')
}

fn arabic_letters(text: &str) -> usize {
    text.chars()
        .filter(|c| matches!(c, '\u{621}'..='\u{64a}' | '\u{66e}'..='\u{6d3}'))
        .count()
}

fn overlap(a: &[f64; 4], b: &[f64; 4], axis: usize) -> f64 {
    a[axis + 2].min(b[axis + 2]) - a[axis].max(b[axis])
}

/// How sure it is that the page is in Arabic.
struct Script {
    words: usize,
    share: f64,
}

impl Script {
    fn of(reads: &[Read]) -> Self {
        let words = reads
            .iter()
            .filter(|r| r.arabic > 2 && r.confidence >= 70)
            .count();
        let all = reads.iter().filter(|r| r.letters > 2).count();
        Self {
            words,
            share: words as f64 / all.max(1) as f64,
        }
    }

    fn is_foreign(&self) -> bool {
        self.words < FEW_ARABIC_WORDS || self.share < WEAK_ARABIC_SHARE
    }

    fn allows(&self, number: &Number, digits: usize) -> bool {
        if self.is_foreign() {
            return false;
        }
        let apart = matches!(number.setting, Setting::Free | Setting::Enclosed);
        let very_clear = apart && number.certainty >= VERY_CLEAR;
        if self.words < ARABIC_WORDS {
            return self.share >= FEW_ARABIC_SHARE && very_clear && digits > 1;
        }
        self.share >= ARABIC_SHARE
            || very_clear && (digits > 2 || digits == 2 && number.setting == Setting::Enclosed)
    }
}

/// Finds the numbers of a page and puts them into its lines.
pub(crate) fn correct(
    lines: &mut Vec<Line>,
    readings: Vec<Reading>,
    width: usize,
    height: usize,
    gray: impl FnOnce() -> Vec<u8>,
) {
    let scale = (width as f64 / PAGE_WIDTH as f64).max(1.);
    let reads: Vec<Read> = readings
        .into_iter()
        .map(|r| read(lines, r, scale))
        .collect();
    let script = Script::of(&reads);
    if script.is_foreign() {
        return;
    }
    let gray = gray();
    let (gray, width, height) = shapes::reduce(gray, width, height, PAGE_WIDTH);
    let heights = |sure: bool| {
        numbers::median(
            reads
                .iter()
                .filter(|r| r.arabic > 2 && (!sure || r.confidence > 50))
                .map(|r| r.bbox[3] - r.bbox[1])
                .collect(),
        )
    };
    let letters = heights(true).or_else(|| heights(false)).unwrap_or(40.);
    let sure: Vec<[f64; 4]> = reads
        .iter()
        .filter(|r| {
            r.arabic > 2 && r.confidence >= 70 && !r.signs.iter().any(|s| is_digit(&s.text))
        })
        .map(|r| r.bbox)
        .collect();
    let ink = shapes::Ink::new(&gray, width, height, (0.06 * letters).max(3.), 3. * letters);
    let found = choose(numbers::find(&ink, letters, &sure), &reads, &script);
    write(lines, &reads, found, scale);
}

fn read(lines: &[Line], reading: Reading, scale: f64) -> Read {
    let word = &lines[reading.line].words[reading.word];
    let place = |b: BBox| [b.left, b.top, b.right, b.bottom].map(|v| f64::from(v) / scale);
    let signs: Vec<Seen> = reading
        .signs
        .into_iter()
        .filter_map(|c| {
            let text: String = c.text.chars().filter(|c| !is_bidi_mark(*c)).collect();
            (!text.is_empty()).then(|| Seen {
                text,
                bbox: place(c.bbox),
            })
        })
        .collect();
    Read {
        line: reading.line,
        word: reading.word,
        bbox: place(word.bbox),
        confidence: word.confidence,
        arabic: signs.iter().map(|s| arabic_letters(&s.text)).sum(),
        letters: signs.iter().filter(|s| is_letter(&s.text)).count(),
        signs,
    }
}

/// The numbers that may go into the text.
fn choose(mut numbers: Vec<Number>, reads: &[Read], script: &Script) -> Vec<Found> {
    // A dot, a stroke and a circle are also Latin signs and marks. They count
    // only beside another clear digit on the page.
    let proven = numbers.iter().any(|n| {
        n.certainty >= CLEAR
            && n.setting != Setting::Tight
            && n.text
                .chars()
                .any(|c| !matches!(c, '٠' | '١' | '٥' | '\u{66b}'))
    });
    if !proven {
        return Vec::new();
    }
    // Of overlapping clear readings the longest wins.
    let rank = |n: &Number| {
        let unclear = n.certainty < CLEAR;
        let length = if unclear { 0 } else { n.text.chars().count() };
        (
            unclear || n.setting == Setting::Tight,
            std::cmp::Reverse(length),
        )
    };
    numbers.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(b.certainty.total_cmp(&a.certainty))
    });
    let mut found: Vec<Found> = Vec::new();
    for number in numbers {
        if !is_plausible(&number, script) {
            continue;
        }
        let taken = found.iter().any(|f| {
            overlap(&f.number.bbox, &number.bbox, 0) > 0.
                && overlap(&f.number.bbox, &number.bbox, 1) > 0.
        });
        if taken {
            continue;
        }
        if let Some(digits) = place(&number, reads) {
            let used = digits
                .iter()
                .any(|d| found.iter().any(|f| f.digits.contains(d)));
            if !used {
                found.push(Found { number, digits });
            }
        }
    }
    found
}

fn count_digits(text: &str) -> usize {
    text.chars().filter(|c| *c != '\u{66b}').count()
}

fn is_plausible(number: &Number, script: &Script) -> bool {
    let digits = count_digits(&number.text);
    if !script.allows(number, digits) || number.setting == Setting::Tight {
        return false;
    }
    let mut signs = number.text.chars();
    if digits > 1 && signs.next() == Some('\u{660}') && signs.next() != Some('\u{66b}') {
        return false;
    }
    let first = number.text.split('\u{66b}').next().unwrap_or_default();
    let least = match number.setting {
        Setting::Enclosed => 0.6,
        _ if first.chars().count() > 2 => 0.55,
        Setting::Free | Setting::Slash if number.text.chars().count() == 2 => 0.6,
        _ => 0.7,
    };
    number.certainty >= least
}

/// The digits a number takes the place of, or nothing when it must stay out.
fn place(number: &Number, reads: &[Read]) -> Option<Vec<(usize, usize)>> {
    let (b, h) = (&number.bbox, number.height);
    let mut digits = Vec::new();
    let mut letters: Vec<(usize, usize)> = Vec::new();
    for (i, read) in reads.iter().enumerate() {
        if overlap(&read.bbox, b, 0) <= -h || overlap(&read.bbox, b, 1) < 0.3 * (b[3] - b[1]) {
            continue;
        }
        for (j, sign) in read.signs.iter().enumerate() {
            let middle = (sign.bbox[0] + sign.bbox[2]) / 2.;
            let shared = overlap(&sign.bbox, b, 0);
            if is_letter(&sign.text) {
                if b[0] + 0.1 * h < middle && middle < b[2] - 0.1 * h || shared > 0.4 * h {
                    letters.push((i, j));
                }
            } else if is_digit(&sign.text)
                && (b[0] <= middle && middle <= b[2]
                    || shared > 0.4 * (sign.bbox[2] - sign.bbox[0]).max(1.))
            {
                digits.push((i, j));
            }
        }
    }
    // A run of digits is replaced whole or not at all.
    let part = digits.iter().any(|&(i, j)| {
        let signs = &reads[i].signs;
        [j.checked_sub(1), Some(j + 1)]
            .into_iter()
            .flatten()
            .any(|n| signs.get(n).is_some_and(|s| is_digit(&s.text)) && !digits.contains(&(i, n)))
    });
    if part {
        return None;
    }
    let length = count_digits(&number.text);
    let apart = matches!(number.setting, Setting::Free | Setting::Enclosed);
    if !letters.is_empty() {
        // The model read letters here. They stay, and a clear number goes
        // beside them when they make up a whole short word.
        let whole = letters.iter().all(|&(i, _)| {
            reads[i]
                .signs
                .iter()
                .enumerate()
                .all(|(j, s)| !is_letter(&s.text) || letters.contains(&(i, j)))
        });
        if !whole || letters.len() > 5 || number.certainty < CLEAR || length < 2 || !apart {
            return None;
        }
    }
    let signs = number.text.chars().count();
    if signs == 1 && number.setting != Setting::Enclosed {
        let free = matches!(number.setting, Setting::Free | Setting::Slash);
        if number.certainty < CLEAR || digits.is_empty() && (number.certainty < 0.95 || !free) {
            return None;
        }
    }
    // Without digits to replace, a comma may well stand between two numbers.
    if digits.is_empty() && (number.certainty < CLEAR || number.text.contains('\u{66b}')) {
        return None;
    }
    Some(digits)
}

fn write(lines: &mut Vec<Line>, reads: &[Read], found: Vec<Found>, scale: f64) {
    let mut texts: Vec<Vec<&str>> = reads
        .iter()
        .map(|r| r.signs.iter().map(|s| s.text.as_str()).collect())
        .collect();
    let mut touched = vec![None::<BBox>; reads.len()];
    let mut added = Vec::new();
    for Found { number, digits } in &found {
        let bbox = BBox {
            left: (number.bbox[0] * scale).floor() as i32,
            top: (number.bbox[1] * scale).floor() as i32,
            right: (number.bbox[2] * scale).ceil() as i32,
            bottom: (number.bbox[3] * scale).ceil() as i32,
        };
        let Some(&(word, sign)) = digits.first() else {
            added.push((number, bbox));
            continue;
        };
        for &(i, j) in digits {
            texts[i][j] = "";
            let old = &lines[reads[i].line].words[reads[i].word].bbox;
            touched[i].get_or_insert(*old);
        }
        texts[word][sign] = &number.text;
        if let Some(b) = &mut touched[word] {
            *b = union(*b, bbox);
        }
    }
    for (read, (text, bbox)) in reads.iter().zip(texts.iter().zip(&touched)) {
        if let Some(bbox) = bbox {
            let word = &mut lines[read.line].words[read.word];
            word.text = text.concat();
            word.bbox = *bbox;
        }
    }
    for (number, bbox) in added {
        insert(lines, number, bbox);
    }
    for line in lines.iter_mut() {
        line.words.retain(|w| !w.text.is_empty());
    }
    lines.retain(|line| !line.words.is_empty());
}

fn union(a: BBox, b: BBox) -> BBox {
    BBox {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

/// Puts a number that the model did not see into the line it stands on, or
/// into a line of its own.
fn insert(lines: &mut Vec<Line>, number: &Number, bbox: BBox) {
    let height = bbox.bottom - bbox.top;
    let word = |language: String, confidence: f64| Word {
        text: number.text.clone(),
        bbox,
        confidence: confidence as u8,
        direction: StrongDirection::Neutral,
        language,
        spaces_before: 1,
        characters: Vec::new(),
    };
    let certainty = number.certainty * 100.;
    let shared = |line: &Line| line.bbox.bottom.min(bbox.bottom) - line.bbox.top.max(bbox.top);
    let near = lines
        .iter_mut()
        .filter(|line| {
            2 * shared(line) > height
                && line.bbox.left - bbox.right < 3 * height
                && bbox.left - line.bbox.right < 3 * height
        })
        .max_by_key(|line| shared(line));
    if let Some(line) = near {
        let middle = |b: &BBox| b.left + b.right;
        let at = line
            .words
            .iter()
            .position(|w| (middle(&w.bbox) > middle(&bbox)) != line.rtl)
            .unwrap_or(line.words.len());
        line.bbox = union(line.bbox, bbox);
        line.paragraph_bbox = union(line.paragraph_bbox, bbox);
        line.block_bbox = union(line.block_bbox, bbox);
        let language = line.words[0].language.clone();
        line.words.insert(at, word(language, certainty));
        return;
    }
    let Some(first) = lines.first() else { return };
    let language = first.words[0].language.clone();
    let orientation = first.orientation;
    let new = |value: fn(&Line) -> usize| lines.iter().map(value).max().unwrap_or(0) + 1;
    let line = Line {
        kind: BlockKind::FlowingText,
        orientation,
        letter_height: height as f32,
        block_bbox: bbox,
        paragraph_bbox: bbox,
        block: new(|l| l.block),
        paragraph: new(|l| l.paragraph),
        bbox,
        baseline: Some([bbox.left, bbox.bottom, bbox.right, bbox.bottom]),
        rtl: true,
        words: vec![word(language, certainty)],
    };
    let at = (0..lines.len())
        .find(|&i| {
            (i == 0 || lines[i - 1].block != lines[i].block)
                && lines[i].block_bbox.top >= bbox.bottom
        })
        .unwrap_or(lines.len());
    lines.insert(at, line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(text: &str, left: f64) -> Seen {
        Seen {
            text: text.into(),
            bbox: [left, 0., left + 10., 30.],
        }
    }

    /// A word whose signs stand side by side, 10 pixels each, first one left.
    fn word(text: &str, left: f64) -> Read {
        let signs: Vec<Seen> = text
            .chars()
            .enumerate()
            .map(|(i, c)| seen(&c.to_string(), left + 10. * i as f64))
            .collect();
        Read {
            line: 0,
            word: 0,
            bbox: [left, 0., left + 10. * signs.len() as f64, 30.],
            confidence: 90,
            arabic: arabic_letters(text),
            letters: text.chars().filter(|c| is_letter(&c.to_string())).count(),
            signs,
        }
    }

    fn number(text: &str, left: f64, right: f64) -> Number {
        Number {
            text: text.into(),
            certainty: 0.99,
            bbox: [left, 0., right, 30.],
            height: 30.,
            setting: Setting::Free,
        }
    }

    #[test]
    fn numbers_are_read_from_their_shapes() {
        // From the index of a Persian history printed in 1910.
        let png = include_bytes!("../../tests/fixtures/arabic-index-1910.png");
        let page = evb_raster_io::decode_png_gray(
            &png[..],
            evb_raster_io::DecodeLimits {
                max_pixels: 1_000_000,
                max_dimension: 10_000,
                max_compressed_bytes: png.len(),
            },
        )
        .unwrap();
        let (width, height) = (page.width(), page.height());
        let gray: Vec<u8> = (0..height).flat_map(|y| page.row(y)).copied().collect();
        let ink = shapes::Ink::new(&gray, width, height, 3., 120.);
        let mut found: Vec<_> = numbers::find(&ink, 40., &[])
            .into_iter()
            .filter(|n| n.certainty > 0.9 && n.text.chars().count() == 3)
            .collect();
        found.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
        let texts: Vec<_> = found.iter().map(|n| n.text.as_str()).collect();
        for number in ["٣٢٤", "٣٢٥", "٣٢٧", "٢١٠"] {
            assert!(texts.contains(&number), "{number} is not in {texts:?}");
        }
    }

    const ARABIC: Script = Script {
        words: 100,
        share: 0.9,
    };

    #[test]
    fn a_number_replaces_whole_runs_of_digits() {
        let reads = [word("(17)", 100.)];
        let found = choose(vec![number("١٢", 110., 130.)], &reads, &ARABIC);
        assert_eq!(found[0].digits, [(0, 1), (0, 2)]);
        // Only the first digit of today's run is covered.
        assert!(choose(vec![number("١٢", 100., 120.)], &reads, &ARABIC).is_empty());
    }

    #[test]
    fn letters_are_never_replaced() {
        // The number stands on a part of a word, so it stays out.
        let reads = [word("كتابو", 100.)];
        assert!(choose(vec![number("١٢", 130., 150.)], &reads, &ARABIC).is_empty());
        // It stands on a whole short word, so it goes beside it.
        let reads = [word("اا", 100.)];
        let found = choose(vec![number("١٢", 100., 120.)], &reads, &ARABIC);
        assert!(found[0].digits.is_empty());
    }

    #[test]
    fn a_page_in_another_script_gets_no_numbers() {
        let french = Script {
            words: 7,
            share: 0.04,
        };
        assert!(choose(vec![number("١٢٣", 0., 30.)], &[], &french).is_empty());
        assert_eq!(choose(vec![number("١٢٣", 0., 30.)], &[], &ARABIC).len(), 1);
    }

    #[test]
    fn of_two_clear_readings_the_longer_wins() {
        let part = Number {
            certainty: 0.999,
            ..number("٨٢", 10., 30.)
        };
        let found = choose(vec![part, number("٤٨٢", 0., 30.)], &[], &ARABIC);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].number.text, "٤٨٢");
    }

    #[test]
    fn circles_alone_are_no_digits() {
        let circles = || vec![number("٥", 0., 10.), number("١٥", 50., 70.)];
        assert!(choose(circles(), &[], &ARABIC).is_empty());
        let mut with_a_digit = circles();
        with_a_digit.push(number("٣٤", 100., 120.));
        assert_eq!(choose(with_a_digit, &[], &ARABIC).len(), 3);
    }

    fn line(words: &[(&str, i32)]) -> Line {
        let words: Vec<Word> = words
            .iter()
            .map(|&(text, left)| Word {
                text: text.into(),
                bbox: BBox {
                    left,
                    top: 100,
                    right: left + 50,
                    bottom: 130,
                },
                confidence: 90,
                direction: StrongDirection::RightToLeft,
                language: "ara".into(),
                spaces_before: 1,
                characters: Vec::new(),
            })
            .collect();
        let bbox = BBox {
            left: 100,
            top: 100,
            right: 400,
            bottom: 130,
        };
        Line {
            kind: BlockKind::FlowingText,
            orientation: crate::Orientation::PageUp,
            letter_height: 30.,
            block_bbox: bbox,
            paragraph_bbox: bbox,
            block: 1,
            paragraph: 1,
            bbox,
            baseline: None,
            rtl: true,
            words,
        }
    }

    fn at(left: i32, top: i32) -> BBox {
        BBox {
            left,
            top,
            right: left + 30,
            bottom: top + 30,
        }
    }

    #[test]
    fn a_missing_number_goes_to_its_place_in_the_line() {
        let mut lines = vec![line(&[("اول", 350), ("ثان", 100)])];
        insert(&mut lines, &number("١٢", 0., 30.), at(250, 100));
        let texts: Vec<_> = lines[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["اول", "١٢", "ثان"]);
    }

    #[test]
    fn a_page_number_gets_a_line_of_its_own() {
        for (top, place) in [(20, 0), (300, 1)] {
            let mut lines = vec![line(&[("اول", 350)])];
            insert(&mut lines, &number("١٢", 0., 30.), at(250, top));
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[place].words[0].text, "١٢");
            assert_ne!(lines[0].block, lines[1].block);
        }
    }
}
