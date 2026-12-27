//! Second reading of the Arabic-Indic digits on an Arabic page.
//!
//! The Arabic model often reads digits as letters or as other digits. A small
//! network looks at the shapes of the page and finds the numbers again. What it
//! finds may change single digits or add a number that is missing. A letter or
//! sign that the model read is never changed or removed.
mod edit;
mod numbers;
mod rules;
mod shapes;

use crate::{BBox, Character, ImageRef, Line, Stop};
use edit::Edit;
use evb_ml::arabic_digits::ArabicDigits;
use numbers::{Number, Setting};
pub(crate) use shapes::Lines;

/// Widest page the network works on. Its sizes fit about 200 dpi.
const PAGE_WIDTH: usize = 1700;
/// Most pixels it works on: a page of this width and twice as high.
const PAGE_AREA: usize = 2 * PAGE_WIDTH * PAGE_WIDTH;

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
    /// Place in the text of the word, when the signs make up this text.
    at: Option<usize>,
    bbox: [f64; 4],
}

struct Read {
    line: usize,
    word: usize,
    bbox: [f64; 4],
    /// The block of text or table cell with this word.
    block: [f64; 4],
    confidence: u8,
    signs: Vec<Seen>,
    arabic: usize,
    letters: usize,
}

struct Found {
    number: Number,
    edit: Edit,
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

/// Whether a number stands in a block. Its edge may cut a little of a digit.
fn is_inside(number: &[f64; 4], block: &[f64; 4], height: f64) -> bool {
    (0..2).all(|axis| {
        number[axis] >= block[axis] - 0.3 * height
            && number[axis + 2] <= block[axis + 2] + 0.3 * height
    })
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

/// Finds the numbers of a page and puts them into its lines. Fails only when
/// the job was cancelled.
pub(crate) fn correct(
    lines: &mut Vec<Line>,
    readings: Vec<Reading>,
    page: ImageRef<'_>,
    stop: Stop<'_>,
) -> Result<(), String> {
    // The first reading stands when there is no network.
    let Some(network) = ArabicDigits::shared() else {
        return Ok(());
    };
    let scale = shapes::reduction(page.size(), PAGE_WIDTH, PAGE_AREA);
    let reads: Vec<Read> = readings
        .into_iter()
        .map(|r| read(lines, r, scale))
        .collect();
    let script = Script::of(&reads);
    if script.is_foreign() {
        return Ok(());
    }
    let (gray, size) = shapes::reduce(&page, scale, stop)?;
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
    let (low, high) = ((0.06 * letters).max(3.), 3. * letters);
    let ink = shapes::Ink::new(network, &gray, size, low, high, stop)?;
    drop(gray);
    let numbers = numbers::find(&ink, letters, &sure, stop)?;
    let found = choose(numbers, &reads, &script, stop)?;
    apply(lines, &reads, &found, scale, stop)
}

fn apply(
    lines: &mut Vec<Line>,
    reads: &[Read],
    found: &[Found],
    scale: f64,
    stop: Stop<'_>,
) -> Result<(), String> {
    stop.check()?;
    let changes = found.iter().filter_map(|f| match &f.edit {
        Edit::Change(changes) => Some(changes),
        Edit::Insert => None,
    });
    edit::write(lines, reads, changes.flatten().collect(), scale);
    for Found { number, edit } in found {
        stop.check()?;
        if *edit == Edit::Insert {
            edit::insert(lines, number, edit::on_page(&number.bbox, scale));
        }
    }
    stop.check()
}

/// Where each sign stands in the text of its word. Direction marks belong to
/// no sign. Nothing when the signs make up another text.
fn places(text: &str, signs: &[&str]) -> Option<Vec<usize>> {
    let mut rest = text.char_indices().filter(|(_, c)| !is_bidi_mark(*c));
    let places = signs
        .iter()
        .map(|sign| {
            let mut at = None;
            for c in sign.chars() {
                let (i, own) = rest.next()?;
                at = at.or(Some(i));
                if own != c {
                    return None;
                }
            }
            at
        })
        .collect::<Option<Vec<_>>>()?;
    rest.next().is_none().then_some(places)
}

fn read(lines: &[Line], reading: Reading, scale: f64) -> Read {
    let word = &lines[reading.line].words[reading.word];
    let place = |b: BBox| [b.left, b.top, b.right, b.bottom].map(|v| f64::from(v) / scale);
    let signs: Vec<(String, BBox)> = reading
        .signs
        .into_iter()
        .map(|c| {
            let text: String = c.text.chars().filter(|c| !is_bidi_mark(*c)).collect();
            (text, c.bbox)
        })
        .filter(|(text, _)| !text.is_empty())
        .collect();
    let texts: Vec<&str> = signs.iter().map(|s| s.0.as_str()).collect();
    let at = places(&word.text, &texts);
    let signs: Vec<Seen> = signs
        .into_iter()
        .enumerate()
        .map(|(i, (text, bbox))| Seen {
            // A digit that is one sign with others cannot change alone.
            at: at
                .as_ref()
                .map(|at| at[i])
                .filter(|_| text.chars().count() == 1),
            text,
            bbox: place(bbox),
        })
        .collect();
    Read {
        line: reading.line,
        word: reading.word,
        bbox: place(word.bbox),
        block: place(lines[reading.line].block_bbox),
        confidence: word.confidence,
        arabic: signs.iter().map(|s| arabic_letters(&s.text)).sum(),
        letters: signs.iter().filter(|s| is_letter(&s.text)).count(),
        signs,
    }
}

/// The numbers that may go into the text.
fn choose(
    mut numbers: Vec<Number>,
    reads: &[Read],
    script: &Script,
    stop: Stop<'_>,
) -> Result<Vec<Found>, String> {
    // A dot, a stroke and a circle are also Latin signs and marks. They count
    // only beside another clear digit on the page.
    let proven = numbers.iter().any(|n| {
        n.certainty >= CLEAR
            && n.setting != Setting::Tight
            && n.digits.iter().any(|d| !matches!(d.value, 0 | 1 | 5))
    });
    if !proven {
        return Ok(Vec::new());
    }
    // Of overlapping clear readings the longest wins.
    let rank = |n: &Number| {
        let unclear = n.certainty < CLEAR;
        let length = if unclear { 0 } else { n.signs() };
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
        stop.check()?;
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
        let Some(edit) = edit::plan(&number, reads) else {
            continue;
        };
        found.push(Found { number, edit });
    }
    Ok(found)
}

fn is_plausible(number: &Number, script: &Script) -> bool {
    let digits = number.digits.len();
    if !script.allows(number, digits) || number.setting == Setting::Tight {
        return false;
    }
    let first = number.commas.first().copied().unwrap_or(digits);
    if digits > 1 && number.digits[0].value == 0 && first != 1 {
        return false;
    }
    let least = match number.setting {
        Setting::Enclosed => 0.6,
        _ if first > 2 => 0.55,
        Setting::Free | Setting::Slash if number.signs() == 2 => 0.6,
        _ => 0.7,
    };
    number.certainty >= least
}

#[cfg(test)]
mod tests {
    mod table;

    use super::*;
    use crate::{BlockKind, Orientation, StrongDirection, Word};
    use numbers::Digit;
    use std::sync::atomic::AtomicBool;

    /// Every sign is 10 pixels wide and 30 high.
    const SIGN: i32 = 10;

    /// The box of so many signs from `left` on the row that starts at `top`.
    fn bbox(left: i32, top: i32, signs: usize) -> BBox {
        BBox {
            left,
            top,
            right: left + SIGN * signs as i32,
            bottom: top + 30,
        }
    }

    /// A line on the page: its top and its words in logical order with the
    /// place of their left edge. Letters run from right to left.
    fn line(block: usize, top: i32, words: &[(&str, i32)]) -> Line {
        let words: Vec<Word> = words
            .iter()
            .map(|&(text, left)| Word {
                text: text.into(),
                bbox: bbox(left, top, plain(text).len()),
                confidence: 90,
                direction: StrongDirection::RightToLeft,
                language: "ara".into(),
                spaces_before: 1,
                characters: Vec::new(),
                cuts: None,
            })
            .collect();
        let left = words.iter().map(|w| w.bbox.left).min().unwrap();
        let right = words.iter().map(|w| w.bbox.right).max().unwrap();
        let bbox = BBox {
            left,
            right,
            ..words[0].bbox
        };
        // The block is wider than the words that were read.
        let block_bbox = BBox {
            left: left - 100,
            right: right + 100,
            ..bbox
        };
        Line {
            kind: BlockKind::FlowingText,
            orientation: Orientation::PageUp,
            letter_height: 30.,
            block_bbox,
            paragraph_bbox: bbox,
            block,
            paragraph: block,
            bbox,
            baseline: None,
            rtl: true,
            words,
        }
    }

    fn plain(text: &str) -> Vec<char> {
        text.chars().filter(|c| !is_bidi_mark(*c)).collect()
    }

    fn readings(lines: &[Line]) -> Vec<Reading> {
        let mut out = Vec::new();
        for (l, line) in lines.iter().enumerate() {
            for (w, word) in line.words.iter().enumerate() {
                let signs = plain(&word.text);
                let count = signs.len();
                let place = |i: usize| {
                    let i = if signs.iter().any(|c| is_letter(&c.to_string())) {
                        count - 1 - i
                    } else {
                        i
                    };
                    bbox(word.bbox.left + SIGN * i as i32, word.bbox.top, 1)
                };
                out.push(Reading {
                    line: l,
                    word: w,
                    signs: signs
                        .iter()
                        .enumerate()
                        .map(|(i, c)| Character {
                            text: c.to_string(),
                            bbox: place(i),
                            confidence: 95.,
                            alternatives: Vec::new(),
                        })
                        .collect(),
                });
            }
        }
        out
    }

    /// A number whose signs start at `left`. A `,` stands for a comma.
    fn number(text: &str, left: i32, top: i32) -> Number {
        let place = |b: BBox| [b.left, b.top, b.right, b.bottom].map(f64::from);
        let mut digits = Vec::new();
        let mut commas = Vec::new();
        for (i, c) in text.chars().enumerate() {
            match c.to_digit(10) {
                Some(value) => digits.push(Digit {
                    value: value as u8,
                    certainty: 0.99,
                    bbox: place(bbox(left + SIGN * i as i32, top, 1)),
                }),
                None => commas.push(digits.len()),
            }
        }
        Number {
            digits,
            commas,
            certainty: 0.99,
            bbox: place(bbox(left, top, text.chars().count())),
            height: 30.,
            setting: Setting::Free,
            whole: true,
        }
    }

    const ARABIC: Script = Script {
        words: 100,
        share: 0.9,
    };

    fn text(lines: &[Line]) -> String {
        let line = |line: &Line| {
            let words: Vec<_> = line.words.iter().map(|w| w.text.as_str()).collect();
            words.join(" ")
        };
        lines.iter().map(line).collect::<Vec<_>>().join("\n")
    }

    fn chosen(numbers: Vec<Number>, reads: &[Read], script: &Script) -> Vec<Found> {
        choose(numbers, reads, script, Stop::default()).unwrap()
    }

    /// The whole text of the page after the second reading.
    fn after(mut lines: Vec<Line>, mut numbers: Vec<Number>) -> String {
        // A number elsewhere on the page proves that it has such digits.
        numbers.push(number("234", 0, 9000));
        let reads: Vec<Read> = readings(&lines)
            .into_iter()
            .map(|r| read(&lines, r, 1.))
            .collect();
        let mut found = chosen(numbers, &reads, &ARABIC);
        found.retain(|f| f.number.bbox[1] < 9000.);
        apply(&mut lines, &reads, &found, 1., Stop::default()).unwrap();
        text(&lines)
    }

    /// One line with one number in it, read again.
    fn again(old: &str, new: &str) -> String {
        let text = after(
            vec![line(1, 100, &[("كتاب", 400), (old, 200), ("باب", 100)])],
            vec![number(new, 200, 100)],
        );
        let rest = text.strip_prefix("كتاب ").unwrap();
        rest.strip_suffix(" باب").unwrap().to_owned()
    }

    #[test]
    fn numbers_that_were_right_stay_as_they_are() {
        for (old, new) in [
            ("١٢٫٣٤", "12,34"),
            ("١٢٣٤٫٥", "1234,5"),
            ("١٬٢٣٤٬٥٦٧", "1,234,567"),
            ("١.٢٣٤", "1,234"),
            ("١٢/٣٤", "12,34"),
            // The network did not see the comma.
            ("١٢٫٣٤", "12834"),
        ] {
            assert_eq!(again(old, new), old);
        }
        let dates = |text: &str| {
            let numbers = vec![
                number("12", 200, 100),
                number("3", 230, 100),
                number("1910", 250, 100),
            ];
            after(vec![line(1, 100, &[(text, 200)])], numbers)
        };
        assert_eq!(dates("١٢/٣/١٩١٠"), "١٢/٣/١٩١٠");
        assert_eq!(dates("١٢/٢/١٩١١"), "١٢/٣/١٩١٠");
    }

    #[test]
    fn number_repair_discards_the_old_digit_positions() {
        let mut lines = vec![line(1, 100, &[("٣٧", 200)])];
        lines[0].words[0].cuts = Some(Box::new([32000]));
        let reads: Vec<_> = readings(&lines)
            .into_iter()
            .map(|r| read(&lines, r, 1.))
            .collect();
        let found = chosen(
            vec![number("34", 200, 100), number("234", 0, 9000)],
            &reads,
            &ARABIC,
        );
        apply(&mut lines, &reads, &found, 1., Stop::default()).unwrap();
        assert_eq!(lines[0].words[0].text, "٣٤");
        assert!(lines[0].words[0].cuts.is_none());
    }

    #[test]
    fn one_wrong_digit_changes_and_the_signs_beside_it_stay() {
        assert_eq!(again("١٢٫٣٧", "12,34"), "١٢٫٣٤");
        assert_eq!(again("١٬٢٣٤٬٥٦١", "1,234,567"), "١٬٢٣٤٬٥٦٧");
        let lines = vec![line(1, 100, &[("(٣٧)", 200)])];
        assert_eq!(after(lines, vec![number("34", 210, 100)]), "(٣٤)");
        assert_eq!(again("\u{200f}٣٧\u{200e}:", "34"), "\u{200f}٣٤\u{200e}:");
    }

    #[test]
    fn digits_keep_their_own_set() {
        assert_eq!(again("17", "17"), "17");
        assert_eq!(again("۱۷", "17"), "۱۷");
        assert_eq!(again("17", "12"), "12");
        assert_eq!(again("۱۷", "12"), "۱۲");
        assert_eq!(again("1٧", "12"), "1٢");
    }

    #[test]
    fn a_doubtful_digit_stays() {
        let mut unsure = number("12", 200, 100);
        unsure.digits[1].certainty = 0.85;
        let lines = || vec![line(1, 100, &[("كتاب", 400), ("١٧", 200)])];
        assert_eq!(after(lines(), vec![unsure]), "كتاب ١٧");
        // The network sees a comma where the text has none.
        assert_eq!(after(lines(), vec![number("1,2", 200, 100)]), "كتاب ١٧");
        // Only a part of today's run.
        assert_eq!(after(lines(), vec![number("2", 200, 100)]), "كتاب ١٧");
    }

    #[test]
    fn missing_digits_of_a_clear_number_are_filled_in() {
        let fill = |old: &str, new: Number| {
            let left = new.bbox[0] as i32 + 40;
            after(vec![line(1, 100, &[("كتاب", 400), (old, left)])], vec![new])
        };
        let new = || number("12345", 200, 100);
        // The model saw the last digit only.
        assert_eq!(fill("٥", new()), "كتاب ١٢٣٤٥");
        assert_eq!(fill("۷", new()), "كتاب ۱۲۳۴۵");
        assert_eq!(fill("7", new()), "كتاب 12345");
        assert_eq!(
            fill("\u{200f}٧\u{200e}", new()),
            "كتاب \u{200f}١٢٣٤٥\u{200e}"
        );
        // It saw digits of two sets, a sign or a letter.
        assert_eq!(fill("1٧", new()), "كتاب 1٧");
        assert_eq!(fill("٧.", number("123456", 200, 100)), "كتاب ٧.");
        assert_eq!(fill("٧ا", number("123456", 200, 100)), "كتاب ٧ا");
        // The number is not clear in every digit or has a comma.
        let mut unsure = new();
        unsure.digits[1].certainty = 0.85;
        assert_eq!(fill("٥", unsure), "كتاب ٥");
        assert_eq!(fill("٥", number("12,45", 200, 100)), "كتاب ٥");
        let near = Number {
            setting: Setting::Near,
            ..new()
        };
        assert_eq!(fill("٥", near), "كتاب ٥");
    }

    #[test]
    fn digits_whose_boxes_run_backwards_keep_their_order() {
        // The model gives و١٠ with the box of ٠ left of the box of ١.
        // The page in `after` draws words with letters just so.
        let backwards = |old, new| {
            after(
                vec![line(1, 100, &[(old, 200)])],
                vec![number(new, 200, 100)],
            )
        };
        assert_eq!(backwards("و١٠", "10"), "و١٠");
        assert_eq!(backwards("و١٧", "10"), "و١٠");
    }

    #[test]
    fn two_changes_in_one_word_keep_their_places() {
        let words = [("٧/٨", 200)];
        let new = vec![number("12", 190, 100), number("34", 220, 100)];
        assert_eq!(after(vec![line(1, 100, &words)], new), "١٢/٣٤");
    }

    #[test]
    fn words_get_no_number_beside_them() {
        assert_eq!(again("اا", "12"), "اا");
        assert_eq!(again("(ص", "12"), "(ص");
        assert_eq!(again("؟؟", "22"), "؟؟");
    }

    #[test]
    fn a_missing_number_goes_to_its_place_in_the_line() {
        let lines = |words| vec![line(1, 100, words)];
        let new = |left| vec![number("12", left, 100)];
        assert_eq!(
            after(lines(&[("اول", 350), ("ثان", 100)]), new(250)),
            "اول ١٢ ثان"
        );
        assert_eq!(after(lines(&[("اول", 350)]), new(400)), "١٢ اول");
        assert_eq!(after(lines(&[("اول", 350)]), new(300)), "اول ١٢");
    }

    #[test]
    fn a_run_from_left_to_right_keeps_its_order() {
        // On the page: abc 12 def اول, in the text: اول abc def.
        let words = [("اول", 350), ("abc", 100), ("def", 200)];
        let lines = || vec![line(1, 100, &words)];
        let new = |left| vec![number("12", left, 100)];
        assert_eq!(after(lines(), new(160)), "اول abc ١٢ def");
        // The number could belong to either side of the run.
        assert_eq!(after(lines(), new(60)), "اول abc def");
        assert_eq!(after(lines(), new(270)), "اول abc def");
    }

    #[test]
    fn a_number_between_two_columns_or_lines_stays_out() {
        let columns = || vec![line(1, 100, &[("اول", 400)]), line(2, 100, &[("ثان", 200)])];
        let new = |left, top| vec![number("12", left, top)];
        assert_eq!(after(columns(), new(300, 100)), "اول\nثان");
        // The other column is far away, so the number has one line.
        assert_eq!(after(columns(), new(460, 100)), "١٢ اول\nثان");
        // A cell of its own beside others.
        assert_eq!(after(columns(), new(800, 100)), "اول\nثان");
        let rows = || vec![line(1, 100, &[("اول", 400)]), line(1, 135, &[("ثان", 400)])];
        assert_eq!(after(rows(), new(450, 118)), "اول\nثان");
    }

    #[test]
    fn a_page_number_gets_a_line_of_its_own() {
        let lines = || vec![line(1, 100, &[("اول", 350)])];
        assert_eq!(after(lines(), vec![number("12", 250, 20)]), "١٢\nاول");
        assert_eq!(after(lines(), vec![number("12", 250, 300)]), "اول\n١٢");
        assert_eq!(
            after(lines(), vec![number("1,2", 250, 300)]),
            "اول",
            "a comma may stand between two numbers"
        );
    }

    #[test]
    fn a_line_without_words_does_not_stop_the_page() {
        let lines = |empty: usize| {
            let mut lines = vec![line(1, 100, &[("اول", 350)]), line(2, 200, &[("ثان", 350)])];
            let words = std::mem::take(&mut lines[empty].words);
            assert_eq!(words.len(), 1);
            lines
        };
        let new = |top| vec![number("12", 250, top)];
        assert_eq!(after(lines(0), new(20)), "١٢\n\nثان");
        assert_eq!(after(lines(1), new(300)), "اول\n\n١٢");
        // Beside the empty line.
        assert_eq!(after(lines(0), new(100)), "\nثان");
        let mut none = lines(0);
        none[1].words.clear();
        assert_eq!(after(none, new(20)), "\n");
    }

    #[test]
    fn a_page_in_another_script_gets_no_numbers() {
        let french = Script {
            words: 7,
            share: 0.04,
        };
        assert!(chosen(vec![number("234", 0, 0)], &[], &french).is_empty());
        assert_eq!(chosen(vec![number("234", 0, 0)], &[], &ARABIC).len(), 1);
    }

    #[test]
    fn of_two_clear_readings_the_longer_wins() {
        let part = Number {
            certainty: 0.999,
            ..number("82", 10, 0)
        };
        let found = chosen(vec![part, number("482", 0, 0)], &[], &ARABIC);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].number.digits.len(), 3);
    }

    #[test]
    fn circles_alone_are_no_digits() {
        let circles = || vec![number("5", 0, 0), number("15", 50, 0)];
        assert!(chosen(circles(), &[], &ARABIC).is_empty());
        let mut with_a_digit = circles();
        with_a_digit.push(number("34", 100, 0));
        assert_eq!(chosen(with_a_digit, &[], &ARABIC).len(), 3);
    }

    /// From the index of a Persian history printed in 1910.
    fn fixture() -> (Vec<u8>, [usize; 2]) {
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
        let size = [page.width(), page.height()];
        let gray = (0..size[1]).flat_map(|y| page.row(y)).copied().collect();
        (gray, size)
    }

    fn inked(gray: &[u8], size: [usize; 2], stop: Stop<'_>) -> Result<shapes::Ink, String> {
        shapes::Ink::new(ArabicDigits::shared().unwrap(), gray, size, 3., 120., stop)
    }

    #[test]
    fn digits_of_two_cells_are_not_one_number() {
        let (gray, size) = fixture();
        let ink = inked(&gray, size, Stop::default()).unwrap();
        let found = numbers::find(&ink, 40., &[], Stop::default()).unwrap();
        let all = found.iter().flat_map(|n| &n.digits);
        let digit = all
            .filter(|d| d.value == 2)
            .max_by(|a, b| a.certainty.total_cmp(&b.certainty));
        let [l, t, r, b] = digit.unwrap().bbox.map(|v| v as usize);
        let (w, h) = (r - l, b - t);
        // The same digit twice with this gap, and a rule in the middle of it.
        let read = |gap: usize, rule: bool| {
            let mut page = vec![230u8; 300 * 200];
            for (left, y) in [100, 100 + w + gap]
                .into_iter()
                .flat_map(|x| (0..h).map(move |y| (x, y)))
            {
                let from = (t + y) * size[0] + l;
                page[(80 + y) * 300 + left..][..w].copy_from_slice(&gray[from..from + w]);
            }
            if rule {
                for y in 5..195 {
                    page[y * 300 + 100 + w + gap / 2..][..2].fill(20);
                }
            }
            let ink = inked(&page, [300, 200], Stop::default()).unwrap();
            let found = numbers::find(&ink, 40., &[], Stop::default()).unwrap();
            let mut read: Vec<_> = found.iter().map(|n| (n.digits.len(), n.whole)).collect();
            read.sort_unstable();
            read
        };
        assert_eq!(read(h / 5, false), [(2, true)]);
        assert_eq!(read(h * 3 / 4, false), [(2, false)]);
        assert_eq!(read(h * 2 / 5, true), [(1, true), (1, true)]);
    }

    #[test]
    fn a_number_of_another_cell_is_left_out() {
        let cells = |old| {
            let mut lines = vec![line(1, 100, &[(old, 200)]), line(2, 300, &[("ثان", 200)])];
            // The cell ends with its text.
            lines[0].block_bbox = lines[0].bbox;
            lines
        };
        // The next cell on the right has a digit that the model missed.
        assert_eq!(after(cells("١"), vec![number("12", 200, 100)]), "١\nثان");
        assert_eq!(
            after(cells("اول"), vec![number("12", 250, 100)]),
            "اول\nثان"
        );
        // The digits stand far apart in one line.
        let apart = |left| Number {
            whole: false,
            ..number("12", left, 100)
        };
        let row = |old| vec![line(1, 100, &[("كتاب", 400), (old, 200)])];
        assert_eq!(after(row("١"), vec![apart(200)]), "كتاب ١");
        assert_eq!(after(row("اول"), vec![apart(300)]), "كتاب اول");
        // Each digit that was read changes in its own cell.
        assert_eq!(after(row("١٧"), vec![apart(200)]), "كتاب ١٢");
    }

    #[test]
    fn a_digit_away_from_the_number_is_not_filled_up() {
        let mut far = number("123", 200, 100);
        for (i, digit) in far.digits.iter_mut().enumerate() {
            let left = [200., 210., 260.][i];
            (digit.bbox[0], digit.bbox[2]) = (left, left + 10.);
        }
        far.bbox[2] = 270.;
        let lines = vec![line(1, 100, &[("كتاب", 400), ("٣", 232)])];
        assert_eq!(after(lines, vec![far]), "كتاب ٣");
    }

    #[test]
    fn numbers_are_read_from_their_shapes() {
        let (gray, size) = fixture();
        let ink = inked(&gray, size, Stop::default()).unwrap();
        let mut found = numbers::find(&ink, 40., &[], Stop::default()).unwrap();
        found.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
        let texts: Vec<String> = found
            .iter()
            .filter(|n| is_plausible(n, &ARABIC))
            .map(|n| {
                n.digits
                    .iter()
                    .map(|d| char::from(b'0' + d.value))
                    .collect()
            })
            .collect();
        assert_eq!(texts, ["324", "327", "325", "575", "231", "210"]);
    }

    #[test]
    fn cancelling_before_changes_leaves_the_first_reading_intact() {
        let mut lines = vec![line(1, 100, &[("١٧", 200)])];
        let reads: Vec<_> = readings(&lines)
            .into_iter()
            .map(|r| read(&lines, r, 1.))
            .collect();
        let found = chosen(vec![number("12", 200, 100)], &reads, &ARABIC);
        let cancelled = AtomicBool::new(true);
        let stop = Stop(Some(&cancelled));
        assert!(apply(&mut lines, &reads, &found, 1., stop).is_err());
        assert_eq!(text(&lines), "١٧");
        apply(&mut lines, &reads, &found, 1., Stop::default()).unwrap();
        assert_eq!(text(&lines), "١٢");
    }

    #[test]
    fn a_cancelled_page_with_no_edits_does_not_complete() {
        let cancelled = AtomicBool::new(true);
        assert!(apply(&mut Vec::new(), &[], &[], 1., Stop(Some(&cancelled))).is_err());
    }

    #[test]
    fn a_cancelled_job_ends_the_second_reading() {
        let (gray, size) = fixture();
        let ink = inked(&gray, size, Stop::default()).unwrap();
        let cancelled = AtomicBool::new(true);
        let stop = Stop(Some(&cancelled));
        let page = ImageRef::Gray {
            width: size[0],
            height: size[1],
            data: &gray,
        };
        assert!(shapes::reduce(&page, 1., stop).is_err());
        assert!(shapes::reduce(&page, 2., stop).is_err());
        assert!(inked(&gray, size, stop).is_err());
        assert!(numbers::find(&ink, 40., &[], stop).is_err());
        let new = || vec![number("234", 0, 0)];
        assert!(choose(new(), &[], &ARABIC, stop).is_err());
        let found = chosen(new(), &[], &ARABIC);
        assert!(apply(&mut Vec::new(), &[], &found, 1., stop).is_err());
    }

    #[test]
    fn a_large_page_is_worked_on_in_a_small_copy() {
        for size in [[1700, 2400], [6000, 7500], [1000, 32_767], [32_767, 1000]] {
            let scale = shapes::reduction(size, PAGE_WIDTH, PAGE_AREA);
            let [w, h] = size.map(|n| n as f64 / scale);
            assert!(w <= PAGE_WIDTH as f64 + 0.01 && w * h <= PAGE_AREA as f64 * 1.001);
        }
        let data: Vec<u8> = (0..4000 * 6)
            .map(|i| if i % 4000 < 2000 { 0 } else { 200 })
            .collect();
        let page = ImageRef::Gray {
            width: 4000,
            height: 6,
            data: &data,
        };
        let (small, size) = shapes::reduce(&page, 2., Stop::default()).unwrap();
        assert_eq!(size, [2000, 3]);
        for row in small.chunks_exact(2000) {
            assert!(row[..1000].iter().all(|v| *v == 0) && row[1000..].iter().all(|v| *v == 200));
        }
    }
}
