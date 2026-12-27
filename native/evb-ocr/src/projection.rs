//! Project the recognition iterator into the document job's coordinate system.
use crate::{
    BBox, BlockKind, Character, Image, ImageRef, Line, Orientation, Recognizer, StrongDirection,
};
use evb_ocr_policy::{
    early::{Glyph, GlyphLine, GlyphWord},
    Baseline, Block, Direction, Line as TextLine, Page, Paragraph, Rect, Word,
};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug)]
pub struct Recognition {
    pub page: Page,
    /// In line and word order. Empty when character alternatives were disabled.
    pub glyphs: Vec<GlyphLine>,
}

impl Recognizer {
    pub fn recognize_page(&self, image: Image) -> Result<Recognition, String> {
        self.recognize_page_borrowed_with_threads(image.as_ref(), 1)
    }

    pub fn recognize_page_borrowed(&self, image: ImageRef<'_>) -> Result<Recognition, String> {
        self.recognize_page_borrowed_with_threads(image, 1)
    }

    pub fn recognize_page_borrowed_with_threads(
        &self,
        image: ImageRef<'_>,
        threads: usize,
    ) -> Result<Recognition, String> {
        let (width, height) = match image {
            ImageRef::Gray { width, height, .. } | ImageRef::Rgb { width, height, .. } => {
                (width as f64, height as f64)
            }
        };
        let mut page = Page {
            width,
            height,
            bbox: [0., 0., width, height],
            blocks: Vec::new(),
        };
        let mut glyphs = Vec::new();
        let mut last = None;
        for line in self.recognize_borrowed_with_threads(image, threads)? {
            if last.map(|(b, _)| b) != Some(line.block) {
                page.blocks.push(Block {
                    bbox: rect(line.block_bbox),
                    paragraphs: Vec::new(),
                });
            }
            let block = page
                .blocks
                .last_mut()
                .expect("block opened at the first line");
            let direction = if line.rtl {
                Direction::Rtl
            } else {
                Direction::Ltr
            };
            if last != Some((line.block, line.paragraph)) {
                block.paragraphs.push(Paragraph {
                    bbox: rect(line.paragraph_bbox),
                    direction,
                    lang: line.words.first().map(|w| w.language.clone()),
                    lines: Vec::new(),
                });
            }
            last = Some((line.block, line.paragraph));
            let paragraph = block
                .paragraphs
                .last_mut()
                .expect("paragraph opened at the first line");
            let mut text = TextLine {
                bbox: rect(line.bbox),
                direction,
                lang: paragraph.lang.clone(),
                letter_height: Some(f64::from(line.letter_height)),
                kind: match line.kind {
                    BlockKind::HeadingText => "header",
                    BlockKind::PullOutText => "textfloat",
                    BlockKind::Caption => "caption",
                    _ => "line",
                }
                .into(),
                ..TextLine::default()
            };
            if line.orientation == Orientation::PageUp {
                text.baseline = baseline(&line);
            } else {
                text.text_angle = Some(360. - f64::from(line.orientation as i32) * 90.);
            }
            if self.options.characters {
                glyphs.push(GlyphLine {
                    bbox: text.bbox,
                    letter_height: f64::from(line.letter_height),
                    words: line
                        .words
                        .iter()
                        .map(|word| glyph_word(&word.characters))
                        .collect(),
                });
            }
            for word in line.words {
                text.words.push(Word {
                    text: word.text.nfc().collect(),
                    cuts: word.cuts,
                    bbox: rect(word.bbox),
                    confidence: f64::from(word.confidence),
                    direction: match word.direction {
                        StrongDirection::LeftToRight => Direction::Ltr,
                        StrongDirection::RightToLeft => Direction::Rtl,
                        StrongDirection::Neutral | StrongDirection::Mix => direction,
                    },
                    lang: Some(word.language),
                });
            }
            paragraph.lines.push(text);
        }
        Ok(Recognition { page, glyphs })
    }
}

fn rect(b: BBox) -> Rect {
    [b.left, b.top, b.right, b.bottom].map(f64::from)
}

// A fitted line runs through two page points. Policy expects the slope and
// intercept relative to the line's bottom left, each rounded to 0.001.
fn baseline(line: &Line) -> Option<Baseline> {
    let [x, y, end_x, end_y] = line.baseline?;
    if x == end_x {
        return None;
    }
    let slope = f64::from(end_y - y) / f64::from(end_x - x);
    let intercept = f64::from(y - line.bbox.bottom) - slope * f64::from(x - line.bbox.left);
    let round = |n: f64| (n * 1000.).round() / 1000.;
    Some(Baseline {
        slope: round(slope),
        intercept: round(intercept),
    })
}

fn glyph_word(symbols: &[Character]) -> GlyphWord {
    let mut chars = Vec::with_capacity(symbols.len());
    for symbol in symbols {
        let mut choices = Vec::<(String, f64)>::new();
        for (text, confidence) in &symbol.alternatives {
            let key: String = text.nfc().collect();
            let score = f64::from(*confidence);
            if let Some((_, previous)) = choices.iter_mut().find(|(k, _)| *k == key) {
                *previous = previous.max(score);
            } else {
                choices.push((key, score));
            }
        }
        // Multi-codepoint symbols share geometry. Only the first slot owns choices.
        for c in symbol.text.nfc() {
            chars.push(Glyph {
                text: c.to_string(),
                confidence: f64::from(symbol.confidence),
                left: f64::from(symbol.bbox.left),
                right: f64::from(symbol.bbox.right),
                choices: std::mem::take(&mut choices),
            });
        }
    }
    GlyphWord { chars }
}
