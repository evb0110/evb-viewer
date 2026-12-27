//! Use the symbols already on the iterator word, in geometric order.
//! Do not request alternatives: they change recognition and number repair.
use crate::StrongDirection;
use evb_ocr_inference::result::WordResult;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn measure(
    word: &WordResult,
    text: &str,
    direction: StrongDirection,
) -> Option<Box<[u16]>> {
    let rtl = match direction {
        StrongDirection::LeftToRight => false,
        // A run of digits inside an RTL word can read the other way
        // even when reversing repeated digits happens to match the text.
        StrongDirection::RightToLeft if text.chars().any(char::is_numeric) => return None,
        StrongDirection::RightToLeft => true,
        StrongDirection::Neutral | StrongDirection::Mix => return None,
    };
    let symbols = &word.symbols;
    let width = i64::from(word.bbox.right) - i64::from(word.bbox.left);
    if width <= 0 || symbols.is_empty() || symbols.len() > text.len() || text.len() > 4096 {
        return None;
    }
    let mut graphemes = text.grapheme_indices(true).skip(1).peekable();
    let mut cuts = Vec::with_capacity(symbols.len() - 1);
    let mut offset = 0;
    let mut previous = 0;
    let mut far = 0;
    for i in 0..symbols.len() {
        let symbol = &symbols[if rtl { symbols.len() - 1 - i } else { i }];
        if symbol.text.is_empty() || !text[offset..].starts_with(&symbol.text) {
            return None;
        }
        let b = symbol.bbox;
        if b.left < word.bbox.left || b.right > word.bbox.right || b.left >= b.right {
            return None;
        }
        let (near, end) = if rtl {
            let x = i64::from(word.bbox.right);
            (x - i64::from(b.right), x - i64::from(b.left))
        } else {
            let x = i64::from(word.bbox.left);
            (i64::from(b.left) - x, i64::from(b.right) - x)
        };
        // A cut must be both a symbol boundary and a grapheme boundary.
        // Otherwise keep all parts of the same mark or ligature together.
        while let Some((at, _)) = graphemes.next_if(|&(at, _)| at <= offset) {
            if at < offset {
                cuts.push(0);
                continue;
            }
            let cut = ((far + near) * i64::from(u16::MAX) + width) / (2 * width);
            if cut <= previous || cut >= i64::from(u16::MAX) || end <= far {
                return None;
            }
            previous = cut;
            cuts.push(cut as u16);
        }
        far = far.max(end);
        offset += symbol.text.len();
    }
    if offset != text.len() {
        return None;
    }
    cuts.extend(graphemes.map(|_| 0));
    (!cuts.is_empty()).then(|| cuts.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BBox;
    use evb_ocr_inference::result::SymbolResult;

    fn symbols(parts: &[(&str, i32, i32)]) -> WordResult {
        WordResult {
            bbox: BBox::new(10, 0, 110, 30),
            symbols: parts
                .iter()
                .map(|&(text, l, r)| SymbolResult {
                    text: text.to_owned(),
                    bbox: BBox::new(l, 0, r, 30),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn ink_gaps_follow_the_word_in_reading_order() {
        use StrongDirection::{LeftToRight, RightToLeft};
        let latin = symbols(&[("m", 10, 82), ("i", 88, 110)]);
        assert_eq!(
            measure(&latin, "mi", LeftToRight).as_deref(),
            Some(&[49151][..])
        );
        let hebrew = symbols(&[("ב", 10, 32), ("א", 38, 110)]);
        assert_eq!(
            measure(&hebrew, "אב", RightToLeft).as_deref(),
            Some(&[49151][..])
        );
        assert_eq!(measure(&hebrew, "בא", RightToLeft), None);
        let mixed = symbols(&[("1", 10, 30), ("1", 30, 60), ("א", 60, 110)]);
        assert_eq!(measure(&mixed, "א11", RightToLeft), None);
        assert_eq!(measure(&latin, "ni", LeftToRight), None);
        let crossed = symbols(&[("m", 50, 110), ("i", 10, 30)]);
        assert_eq!(measure(&crossed, "mi", LeftToRight), None);
    }

    #[test]
    fn one_piece_for_a_ligature_or_a_letter_with_an_accent() {
        let ligature = symbols(&[("fi", 10, 110)]);
        assert_eq!(
            measure(&ligature, "fi", StrongDirection::LeftToRight).as_deref(),
            Some(&[0][..])
        );
        let word = symbols(&[("fi", 10, 55), ("e", 65, 110), ("\u{301}", 78, 90)]);
        assert_eq!(
            measure(&word, "fie\u{301}", StrongDirection::LeftToRight).as_deref(),
            Some(&[0, 32768][..])
        );
    }
}
