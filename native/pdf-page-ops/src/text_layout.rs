//! Glyph shaping and line breaking, shared by editing and print synthesis.

use super::*;
use harfrust::{Buffer, Direction, Font as HarfFont, ShapeOptions, ShaperFont};
use std::ops::Range;
use std::sync::OnceLock;
use unicode_bidi::{BidiInfo, Level, ParagraphInfo};
use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug)]
pub(crate) struct Glyph {
    pub id: u16,
    pub font: usize,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Default)]
pub(crate) struct Line {
    pub text: String,
    pub glyphs: Vec<Glyph>,
    pub substituted: bool,
    pub width: f64,
    pub rtl: bool,
}

// Bidi runs may contain several scripts. HarfBuzz requires one script per run;
// Common/Inherited characters retain their surrounding script.
fn script_runs(text: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = range.start;
    let mut script = Script::Common;
    for (offset, cluster) in text[range.clone()].grapheme_indices(true) {
        let next = cluster.chars().next().unwrap().script();
        if matches!(next, Script::Common | Script::Inherited) {
            continue;
        }
        if script != Script::Common && script != next {
            ranges.push(start..range.start + offset);
            start = range.start + offset;
        }
        script = next;
    }
    if start < range.end {
        ranges.push(start..range.end);
    }
    ranges
}

type Face<'a> = (ShaperFont<'a, 'a>, FontRef<'a>, Option<&'a [[u32; 2]]>);

pub(super) fn covers(face: &FontRef<'_>, c: char) -> bool {
    let c = if c == '\t' { ' ' } else { c };
    invisible(c) || face.charmap().map(c).is_some()
}

/// As on screen, a grapheme cluster takes the first bundled face claiming it.
pub(super) fn claims(face: &FontRef<'_>, range: Option<&[[u32; 2]]>, cluster: &str) -> bool {
    let claimed = |c| range.is_some_and(|r| r.iter().any(|r| (r[0]..=r[1]).contains(&c)));
    cluster
        .chars()
        .all(|c| claimed(c as u32) && covers(face, c))
}

fn shape_line(
    fonts: &[Face<'_>],
    text: &str,
    bidi: &BidiInfo<'_>,
    paragraph: &ParagraphInfo,
    range: Range<usize>,
    font_size: f64,
) -> Line {
    if range.is_empty() {
        return Line {
            rtl: paragraph.level.is_rtl(),
            ..Line::default()
        };
    }
    let logical_text = &text[range.clone()];
    let show_hyphen = range.end < text.len() && logical_text.ends_with('\u{00ad}');
    let rendered_text = if show_hyphen {
        format!("{}-", logical_text.trim_end_matches('\u{00ad}'))
    } else {
        logical_text.to_string()
    };
    let text = rendered_text.as_str();
    // Preserve paragraph-resolved levels across wraps, but only copy the line
    // being measured. visual_runs otherwise copies the entire paragraph for
    // every width probe, which becomes quadratic in narrow text boxes.
    let line_paragraph = ParagraphInfo {
        range: 0..text.len(),
        level: paragraph.level,
    };
    let line_bidi = BidiInfo {
        text,
        original_classes: bidi.original_classes[range.start..range.start + text.len()].to_vec(),
        levels: bidi.levels[range.start..range.start + text.len()].to_vec(),
        paragraphs: vec![line_paragraph.clone()],
    };
    let mut substituted = false;
    let mut glyphs = Vec::new();
    let mut advance = 0.0;
    let (levels, runs) = line_bidi.visual_runs(&line_paragraph, 0..text.len());
    for run in runs {
        let rtl = levels[run.start].is_rtl();
        let mut scripts = script_runs(text, run);
        if rtl {
            scripts.reverse();
        }
        for script in scripts {
            // A document program (printing) claims only complete joining
            // words, so a partial program never splits a word.
            let joining = |(_, g): &(usize, &str)| {
                g.starts_with(|c: char| c.is_alphabetic() || "\u{00ad}\u{200c}\u{200d}".contains(c))
            };
            let clusters: Vec<_> = text[script.clone()].grapheme_indices(true).collect();
            let mut font_runs: Vec<(usize, Range<usize>)> = Vec::new();
            for word in clusters.chunk_by(|a, b| joining(a) && joining(b)) {
                let whole = fonts.iter().position(|(_, face, range)| {
                    range.is_none() && word.iter().all(|(_, g)| g.chars().all(|c| covers(face, c)))
                });
                for (offset, cluster) in word {
                    let claimed = |(_, face, range): &Face<'_>| claims(face, *range, cluster);
                    let index = whole
                        .or_else(|| fonts.iter().position(claimed))
                        .unwrap_or(fonts.len() - 1);
                    let end = script.start + offset + cluster.len();
                    match font_runs.last_mut() {
                        Some((i, run)) if *i == index => run.end = end,
                        _ => font_runs.push((index, script.start + offset..end)),
                    }
                }
            }
            if rtl {
                font_runs.reverse();
            }
            for (index, run) in font_runs {
                let (font, face, _) = &fonts[index];
                let scale = font_size / f64::from(font.units_per_em());
                let mut buffer = Buffer::new();
                // Neighbouring clusters in other fonts keep their joining forms.
                buffer.set_pre_context(&text[script.start..run.start]);
                buffer.set_post_context(&text[run.end..script.end]);
                let segment: String = text[run]
                    .chars()
                    .map(|c| {
                        if covers(face, c) {
                            c
                        } else {
                            substituted = true;
                            '�'
                        }
                    })
                    .collect();
                buffer.push_str(&segment);
                buffer.guess_segment_properties();
                buffer.set_direction(if rtl {
                    Direction::RightToLeft
                } else {
                    Direction::LeftToRight
                });
                harfrust::shape(font, &mut buffer, ShapeOptions::default())
                    .expect("OpenType shaping");
                for (info, position) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                    if segment.as_bytes().get(info.cluster as usize) == Some(&b'\t') {
                        let metrics = face.glyph_metrics(Size::unscaled(), LocationRef::default());
                        let space = face
                            .charmap()
                            .map(' ')
                            .and_then(|g| metrics.advance_width(g));
                        let tab_stop = 4.0 * f64::from(space.unwrap_or(0.0)) * scale;
                        if tab_stop > 0.0 {
                            advance = ((advance / tab_stop).floor() + 1.0) * tab_stop;
                        }
                        continue;
                    }
                    glyphs.push(Glyph {
                        id: info.glyph_id as u16,
                        font: index,
                        x: advance + f64::from(position.x_offset) * scale,
                        y: f64::from(position.y_offset) * scale,
                    });
                    advance += f64::from(position.x_advance) * scale;
                }
            }
        }
    }
    Line {
        text: logical_text.to_string(),
        glyphs,
        substituted,
        width: advance,
        rtl: paragraph.level.is_rtl(),
    }
}

pub(crate) fn layout(text: &str, width: f64, font_size: f64) -> Vec<Line> {
    layout_with_fonts(text, width, font_size, &FONTS, None)
}

fn bundled_harf_fonts() -> &'static [HarfFont; 3] {
    static BUNDLED: OnceLock<[HarfFont; 3]> = OnceLock::new();
    BUNDLED
        .get_or_init(|| FONTS.map(|bytes| HarfFont::new(bytes, 0).expect("bundled font program")))
}

pub(crate) fn layout_with_fonts(
    text: &str,
    width: f64,
    font_size: f64,
    programs: &[&[u8]],
    paragraph_level: Option<Level>,
) -> Vec<Line> {
    let faces: Vec<_> = programs
        .iter()
        .map(|bytes| FontRef::from_index(bytes, 0).expect("resolved font program"))
        .collect();
    let bundled = bundled_harf_fonts();
    let harf_fonts: Vec<_> = programs
        .iter()
        .map(|program| {
            if let Some(index) = FONTS.iter().position(|font| std::ptr::eq(*font, *program)) {
                bundled[index].clone()
            } else {
                HarfFont::new(program.to_vec(), 0).expect("resolved font program")
            }
        })
        .collect();
    let shapers: Vec<_> = faces
        .iter()
        .zip(&harf_fonts)
        .zip(programs)
        .map(|((face, harf_font), program)| {
            (
                ShaperFont::new(harf_font),
                face.clone(),
                face_range(program),
            )
        })
        .collect();
    wrap(
        text,
        width,
        paragraph_level,
        |text, bidi, paragraph, range| {
            shape_line(&shapers, text, bidi, paragraph, range, font_size)
        },
    )
}

pub(crate) fn layout_simple(
    text: &str,
    width: f64,
    size: f64,
    font: &crate::text_box_font::SimpleFont,
) -> Vec<Line> {
    wrap(text, width, Some(Level::ltr()), |text, _, _, range| {
        let text = &text[range];
        // Spaces hanging at the line's end are not measured, as the wrap measures it.
        let visible = text.trim_end_matches([' ', '\t']);
        let width = visible
            .chars()
            .filter_map(|c| font.encoding.encode_char(c))
            .map(|code| font.advances[usize::from(code)] * size / 1000.0)
            .sum();
        Line {
            text: text.to_string(),
            width,
            ..Line::default()
        }
    })
}

fn wrap(
    text: &str,
    width: f64,
    paragraph_level: Option<Level>,
    shape: impl Fn(&str, &BidiInfo<'_>, &ParagraphInfo, Range<usize>) -> Line,
) -> Vec<Line> {
    // Match CSS segment-break normalization. Contents retains the original text.
    let normalized = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n");
    let mut result = Vec::new();
    for paragraph_text in normalized.split('\n') {
        if paragraph_text.is_empty() {
            result.push(Line::default());
            continue;
        }
        let bidi = BidiInfo::new(paragraph_text, paragraph_level);
        let paragraph = &bidi.paragraphs[0];
        let boundaries: Vec<usize> = paragraph_text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .chain(std::iter::once(paragraph_text.len()))
            .collect();
        let breaks: HashSet<usize> = unicode_linebreak::linebreaks(paragraph_text)
            .map(|(offset, _)| offset)
            .collect();
        let mut start = 0;
        while start + 1 < boundaries.len() {
            let fits = |end: usize| {
                let trimmed = paragraph_text[boundaries[start]..boundaries[end]]
                    .trim_end_matches([' ', '\t']);
                shape(
                    paragraph_text,
                    &bidi,
                    paragraph,
                    boundaries[start]..boundaries[start] + trimmed.len(),
                )
                .width
                    <= width
            };
            // Exponential search keeps a 64 KiB paragraph in a narrow box linear
            // in paragraph size, rather than reshaping its entire tail per line.
            let mut fit = start + 1;
            let mut probe = fit;
            let last = boundaries.len() - 1;
            while probe < last && fits(probe) {
                fit = probe;
                probe = (start + 2 * (probe - start)).min(last);
            }
            if fits(probe) {
                fit = probe;
            } else {
                let mut upper = probe;
                while fit + 1 < upper {
                    let middle = fit + (upper - fit) / 2;
                    if fits(middle) {
                        fit = middle;
                    } else {
                        upper = middle;
                    }
                }
            }
            let end = if fit == last {
                last
            } else {
                (start + 1..=fit)
                    .rev()
                    .find(|index| breaks.contains(&boundaries[*index]))
                    .unwrap_or(fit)
            };
            result.push(shape(
                paragraph_text,
                &bidi,
                paragraph,
                boundaries[start]..boundaries[end],
            ));
            start = end;
        }
    }
    result
}
