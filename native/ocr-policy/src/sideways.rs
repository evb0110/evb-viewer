//! Sideways text reads upwards or downwards, but recognition assumes one of
//! the two for the whole page. A block that does not read clearly is read again
//! the other way round.
use super::*;
use crate::raster::{compose, readability};

/// A sideways block to read the other way round.
#[derive(Clone, Debug, PartialEq)]
pub struct Doubtful {
    page: usize,
    block: usize,
    angle: f64,
    bbox: Rect,
}

/// Whether one line of the block reads clearly. The other way round it would be
/// lost, even where the block as a whole reads better.
fn holds_clear_line(block: &Block) -> bool {
    block.paragraphs.iter().any(|paragraph| {
        paragraph.lines.iter().any(|line| {
            // Readability only scores letters. It cannot compare a numeric
            // scale with a turned caption, even when the digits are uncertain.
            let numeric = !line.words.iter().any(|w| w.text.contains(letter));
            if line
                .words
                .iter()
                .any(|w| (numeric || w.confidence >= 82.) && w.text.contains(number))
            {
                return true;
            }
            let line = Block {
                bbox: line.bbox,
                paragraphs: vec![Paragraph {
                    lines: vec![line.clone()],
                    ..Paragraph::default()
                }],
            };
            readability(&alone(&line)).clearly_readable()
        })
    })
}

fn alone(block: &Block) -> [Page; 1] {
    [Page {
        blocks: vec![block.clone()],
        ..Page::default()
    }]
}

pub fn doubtful(pages: &[Page]) -> Vec<Doubtful> {
    let mut found = vec![];
    for (page, p) in pages.iter().enumerate() {
        for (block, b) in p.blocks.iter().enumerate() {
            let mut lines = b.paragraphs.iter().flat_map(|p| &p.lines);
            let Some(angle) = lines.next().and_then(|l| l.text_angle) else {
                continue;
            };
            if (angle == 90. || angle == 270.)
                && lines.all(|l| l.text_angle == Some(angle))
                && !readability(&alone(b)).clearly_readable()
                && !holds_clear_line(b)
            {
                found.push(Doubtful {
                    page,
                    block,
                    angle,
                    bbox: b.bbox,
                });
            }
        }
    }
    found
}

impl Doubtful {
    /// The block with the white edge recognition needs.
    pub fn crop(&self) -> Rect {
        let [l, t, r, b] = self.bbox;
        let edge = ((r - l).min(b - t) * 0.25).max(8.);
        [l - edge, t - edge, r + edge, b + edge]
    }

    /// The clockwise orientation the crop has if its text runs the other way.
    pub fn detected_turn(&self) -> u16 {
        self.angle as u16
    }

    /// Takes `reread`, the pages of the turned crop, if they read better.
    /// `inverse` maps their pixels to the crop, which starts at `origin`.
    pub fn resolve(
        &self,
        pages: &mut [Page],
        reread: Vec<Page>,
        inverse: Affine,
        origin: (f64, f64),
    ) -> bool {
        let Some(old) = pages
            .get_mut(self.page)
            .and_then(|p| p.blocks.get_mut(self.block))
        else {
            return false;
        };
        let [a, b, c, d, e, f] = compose([1., 0., 0., 1., origin.0, origin.1], inverse);
        let place = |[l, t, r, bottom]: Rect| {
            let at = |x: f64, y: f64| (a * x + c * y + e, b * x + d * y + f);
            let ((x, y), (u, v)) = (at(l, t), at(r, bottom));
            [x.min(u), y.min(v), x.max(u), y.max(v)]
        };
        let kind = old
            .paragraphs
            .iter()
            .flat_map(|p| &p.lines)
            .next()
            .map(|l| l.kind.clone())
            .unwrap_or_default();
        let mut paragraphs = vec![];
        for mut paragraph in reread
            .into_iter()
            .flat_map(|p| p.blocks)
            .flat_map(|b| b.paragraphs)
        {
            // Only text that is upright in the turned crop runs this way.
            paragraph.lines.retain_mut(|line| {
                line.words.retain_mut(|word| {
                    word.bbox = place(word.bbox);
                    let [l, t, r, b] = word.bbox;
                    let (x, y) = ((l + r) * 0.5, (t + b) * 0.5);
                    (self.bbox[0]..=self.bbox[2]).contains(&x)
                        && (self.bbox[1]..=self.bbox[3]).contains(&y)
                });
                line.bbox = place(line.bbox);
                line.kind.clone_from(&kind);
                line.baseline = None;
                line.text_angle.replace(360. - self.angle).is_none() && !line.words.is_empty()
            });
            if let Some(bbox) = paragraph.lines.iter().map(|l| l.bbox).reduce(union) {
                paragraph.bbox = bbox;
                paragraphs.push(paragraph);
            }
        }
        let new = Block {
            bbox: old.bbox,
            paragraphs,
        };
        let better = readability(&alone(&new)).beats(&readability(&alone(old)));
        if better {
            *old = new;
        }
        better
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Raster;

    fn page(text: &str, bbox: Rect, confidence: f64, angle: Option<f64>) -> Page {
        Page {
            blocks: vec![Block {
                bbox,
                paragraphs: vec![Paragraph {
                    bbox,
                    lines: vec![Line {
                        kind: "line".into(),
                        bbox,
                        text_angle: angle,
                        words: vec![Word {
                            text: text.into(),
                            bbox,
                            confidence,
                            ..Word::default()
                        }],
                        ..Line::default()
                    }],
                    ..Paragraph::default()
                }],
            }],
            ..Page::default()
        }
    }

    const CAPTION: Rect = [300., 100., 320., 260.];

    fn reread(block: &Doubtful, pages: &mut [Page], text: &str, confidence: f64) -> bool {
        // Its crop is 200 px tall, so the turned crop is 200 px wide.
        let crop = Raster {
            width: 40.,
            height: 200.,
            ..Raster::default()
        };
        let turned = crop.turned(block.detected_turn());
        // The word starts 20 px into the turned crop, 10 px below its top.
        block.resolve(
            pages,
            vec![page(text, [20., 10., 60., 30.], confidence, None)],
            turned.preprocess_inverse.unwrap(),
            (290., 80.),
        )
    }

    #[test]
    fn a_turned_letter_cannot_replace_a_clear_numeric_scale() {
        for confidence in [96., 80., 15.] {
            for angle in [90., 270.] {
                let mut pages = [page("10", CAPTION, confidence, Some(angle))];
                let words = &mut pages[0].blocks[0].paragraphs[0].lines[0].words;
                let top = [300., 100., 320., 140.];
                let bottom = [300., 220., 320., 260.];
                let (first, second) = if angle == 90. {
                    (bottom, top)
                } else {
                    (top, bottom)
                };
                words[0].bbox = first;
                words.push(Word {
                    text: "11".into(),
                    bbox: second,
                    confidence,
                    ..Word::default()
                });
                for block in doubtful(&pages) {
                    reread(&block, &mut pages, "I", 20.);
                }
                assert_eq!(
                    pages[0]
                        .words()
                        .map(|w| (w.text.as_str(), w.bbox))
                        .collect::<Vec<_>>(),
                    [("10", first), ("11", second)],
                    "angle {angle}, confidence {confidence}",
                );
            }
        }
    }

    #[test]
    fn a_caption_running_the_other_way_is_read_again() {
        for angle in [90., 270.] {
            let mut pages = vec![page("uoıʇdɐɔ", CAPTION, 30., Some(angle))];
            let found = doubtful(&pages);
            assert_eq!(found.len(), 1);
            assert!(reread(&found[0], &mut pages, "Caption", 95.));
            let line = pages[0].lines().next().unwrap();
            assert_eq!(line.words[0].text, "Caption");
            assert_eq!(line.text_angle, Some(360. - angle));
            // Text running upwards (90) starts at the bottom of the block.
            let expected = if angle == 90. {
                [300., 100., 320., 140.]
            } else {
                [300., 220., 320., 260.]
            };
            assert_eq!(line.words[0].bbox, expected);
        }
    }

    #[test]
    fn a_worse_or_empty_reading_changes_nothing() {
        let mut pages = vec![page("Side", CAPTION, 80., Some(90.))];
        let found = doubtful(&pages);
        for reread in [
            vec![],
            vec![page("epıS", [20., 10., 60., 30.], 40., None)],
            vec![page("Sideways", [20., 10., 60., 30.], 95., Some(90.))],
        ] {
            assert!(!found[0].resolve(&mut pages, reread, [0., 1., -1., 0., 40., 0.], (290., 80.)));
        }
        assert_eq!(pages[0].words().next().unwrap().text, "Side");
    }

    #[test]
    fn a_clear_line_keeps_its_block_from_being_turned() {
        let mut pages = [page("A clear caption", CAPTION, 95., Some(90.))];
        let other = page("uoıʇdɐɔ ɹǝɥʇouɐ sı sıɥʇ puɐ", CAPTION, 20., Some(90.));
        let lines = &mut pages[0].blocks[0].paragraphs[0].lines;
        lines.extend(other.lines().cloned());
        assert!(!readability(&pages).clearly_readable());
        assert!(doubtful(&pages).is_empty());
    }

    #[test]
    fn upright_and_clearly_read_blocks_are_not_read_again() {
        assert!(doubtful(&[page("Upright", CAPTION, 10., None)]).is_empty());
        assert!(doubtful(&[page("A clear caption", CAPTION, 95., Some(90.))]).is_empty());
    }
}
