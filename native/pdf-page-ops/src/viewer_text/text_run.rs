//! Selective Unicode normalization, glyph classification, and UAX #9 bidi
//! reordering matching PDF.js `getTextContent` semantics.

use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};
use unicode_normalization::UnicodeNormalization;

/// Selective NFKC normalization matching PDF.js `normalizeUnicode` (`src/shared/util.js`).
pub(super) fn normalize_unicode_pdfjs(input: &str) -> String {
    if !input.chars().any(needs_pdfjs_normalization) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '\u{FB05}' {
            out.push_str("\u{017F}t");
        } else if needs_pdfjs_normalization(ch) {
            for n in ch.nfkc() {
                out.push(n);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn needs_pdfjs_normalization(ch: char) -> bool {
    let c = ch as u32;
    matches!(
        c,
        0x00A0
            | 0x00B5
            | 0x037E
            | 0x0EB3
            | 0x2000..=0x200A
            | 0x202F
            | 0x2126
            | 0xFB00..=0xFB06
            | 0xFB20..=0xFB36
            | 0xFB38..=0xFB3C
            | 0xFB3E
            | 0xFB40
            | 0xFB41
            | 0xFB43
            | 0xFB44
            | 0xFB46..=0xFBA1
            | 0xFBA4..=0xFBA9
            | 0xFBAE..=0xFBB1
            | 0xFBD3..=0xFBDC
            | 0xFBDE..=0xFBE7
            | 0xFBEA..=0xFBF8
            | 0xFBFC
            | 0xFBFD
            | 0xFC00..=0xFC5D
            | 0xFC64..=0xFCF1
            | 0xFCF5..=0xFD3D
            | 0xFD88
            | 0xFDF4
            | 0xFDFA
            | 0xFDFB
            | 0xFE71
            | 0xFE77
            | 0xFE79
            | 0xFE7B
            | 0xFE7D
    )
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GlyphCategory {
    pub(super) is_whitespace: bool,
    pub(super) is_zero_width_diacritic: bool,
    pub(super) is_invisible_format_mark: bool,
}

pub(super) fn classify_glyph_text(text: &str) -> GlyphCategory {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return GlyphCategory {
            is_whitespace: false,
            is_zero_width_diacritic: false,
            is_invisible_format_mark: false,
        };
    };
    if chars.next().is_some() {
        return GlyphCategory {
            is_whitespace: text.chars().all(char::is_whitespace),
            is_zero_width_diacritic: false,
            is_invisible_format_mark: false,
        };
    }
    GlyphCategory {
        is_whitespace: first.is_whitespace(),
        is_zero_width_diacritic: is_nonspacing_mark(first),
        is_invisible_format_mark: is_invisible_format(first),
    }
}

fn is_nonspacing_mark(c: char) -> bool {
    let u = c as u32;
    bidi_class(c) == BidiClass::NSM
        || matches!(
            u,
            0x0300..=0x036F
                | 0x0591..=0x05BD
                | 0x05BF
                | 0x05C1..=0x05C2
                | 0x05C4..=0x05C5
                | 0x05C7
                | 0x0610..=0x061A
                | 0x064B..=0x065F
                | 0x0670
                | 0x06D6..=0x06DC
                | 0x06DF..=0x06E4
                | 0x06E7..=0x06E8
                | 0x06EA..=0x06ED
                | 0x0730..=0x074A
        )
}

fn is_invisible_format(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
    )
}

/// Applies PDF.js-compatible bidi direction detection and visual-to-logical reordering.
/// For vertical chunks, preserves text order verbatim and emits `"ttb"`.
/// For `is_actual_text == true`, preserves the logical string verbatim and computes `dir` only.
pub(super) fn run_bidi_transform(
    text: &str,
    is_actual_text: bool,
    vertical: bool,
) -> (String, &'static str) {
    if vertical {
        return (text.to_string(), "ttb");
    }
    if text.is_empty() {
        return (String::new(), "ltr");
    }
    let mut char_count = 0usize;
    let mut num_bidi = 0usize;
    for ch in text.chars() {
        char_count += 1;
        if matches!(bidi_class(ch), BidiClass::R | BidiClass::AL | BidiClass::AN) {
            num_bidi += 1;
        }
    }
    if num_bidi == 0 {
        return (text.to_string(), "ltr");
    }
    let is_ltr = (num_bidi as f64 / char_count as f64) < 0.3 && char_count > 4;
    let dir = if is_ltr { "ltr" } else { "rtl" };
    if is_actual_text {
        return (text.to_string(), dir);
    }
    let start_level = if is_ltr { Level::ltr() } else { Level::rtl() };
    let bidi = BidiInfo::new(text, Some(start_level));
    let Some(paragraph) = bidi.paragraphs.first() else {
        return (text.to_string(), dir);
    };
    let reordered = bidi.reorder_line(paragraph, 0..text.len());
    (reordered.into_owned(), dir)
}
