//! Selective Unicode normalization, glyph classification, and UAX #9 bidi
//! reordering matching PDF.js `getTextContent` semantics.

use std::ops::Range;

use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};
use unicode_normalization::UnicodeNormalization;

/// Adobe glyph names describe logical sequences, even inside visual RTL
/// runs. Explicit ToUnicode strings use the text run's ordinary bidi order.
#[derive(Clone, Debug, Default)]
pub(super) struct TextRun {
    text: String,
    rtl_glyphs: Vec<Range<usize>>,
}

impl TextRun {
    pub(super) fn push_space(&mut self) {
        self.text.push(' ');
    }

    pub(super) fn push_glyph(
        &mut self,
        input: &str,
        disable_normalization: bool,
        from_encoding: bool,
    ) {
        let start = self.text.len();
        if disable_normalization || !input.chars().any(needs_pdfjs_normalization) {
            self.text.push_str(input);
        } else {
            append_normalized(&mut self.text, input);
        }
        // Every RTL base scalar takes at least two UTF-8 bytes.
        if !from_encoding || self.text.len() - start < 4 {
            return;
        }
        let mut chars = self.text[start..].chars();
        if matches!(
            chars.next().map(bidi_class),
            Some(BidiClass::R | BidiClass::AL)
        ) && !chars.as_str().is_empty()
            && chars.all(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL | BidiClass::NSM))
        {
            self.rtl_glyphs.push(start..self.text.len());
        }
    }
}

/// Selective NFKC normalization matching PDF.js `normalizeUnicode`.
fn append_normalized(out: &mut String, input: &str) {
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
            is_whitespace: text.chars().all(is_pdfjs_whitespace),
            is_zero_width_diacritic: false,
            is_invisible_format_mark: false,
        };
    }
    let is_whitespace = is_pdfjs_whitespace(first);
    GlyphCategory {
        is_whitespace,
        is_zero_width_diacritic: !is_whitespace && is_nonspacing_mark(first),
        is_invisible_format_mark: !is_whitespace && is_invisible_format(first),
    }
}

/// Matches ECMAScript `/^\s/u` used by PDF.js `SpecialCharRegExp` (includes
/// `U+FEFF` / `zerowidthjoiner`, excludes `U+0085`).
fn is_pdfjs_whitespace(c: char) -> bool {
    c == '\u{FEFF}' || (c != '\u{0085}' && c.is_whitespace())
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

/// Matches BMP `\p{Cf}` (excluding `U+FEFF`, matched first as `\s`) in PDF.js `SpecialCharRegExp`.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFFF9..=0xFFFB
    )
}

/// Applies PDF.js-compatible bidi direction detection and visual-to-logical reordering.
/// For vertical chunks, preserves text order verbatim and emits `"ttb"`.
/// For `is_actual_text == true`, preserves the logical string verbatim and computes `dir` only.
pub(super) fn run_bidi_transform(
    run: &TextRun,
    is_actual_text: bool,
    vertical: bool,
) -> (String, &'static str) {
    let text = run.text.as_str();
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
    if run.rtl_glyphs.is_empty() {
        return (
            bidi.reorder_line(paragraph, 0..text.len()).into_owned(),
            dir,
        );
    }
    // unicode-bidi reverses individual scalars in an RTL run. Reverse
    // the text between compound glyphs, keeping each glyph intact.
    let (levels, runs) = bidi.visual_runs(paragraph, 0..text.len());
    let mut output = String::with_capacity(text.len());
    for range in runs {
        if !levels[range.start].is_rtl() {
            output.push_str(&text[range]);
            continue;
        }
        let first = run.rtl_glyphs.partition_point(|g| g.start < range.start);
        let last = run.rtl_glyphs.partition_point(|g| g.end <= range.end);
        let mut end = range.end;
        for glyph in run.rtl_glyphs[first..last.max(first)].iter().rev() {
            output.extend(text[glyph.end..end].chars().rev());
            output.push_str(&text[glyph.clone()]);
            end = glyph.start;
        }
        output.extend(text[range.start..end].chars().rev());
    }
    (output, dir)
}
