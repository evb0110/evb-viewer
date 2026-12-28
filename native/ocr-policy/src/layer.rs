use super::*;
use crate::raster::Raster;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layer {
    pub raster_width_px: f64,
    pub raster_height_px: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_width_px: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_height_px: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preprocess_inverse: Option<Affine>,
    pub blocks: Vec<LayerBlock>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerBlock {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_cell: Option<TableCell>,
    pub lines: Vec<LayerLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCell {
    pub table_id: u32,
    pub row: u32,
    pub col: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_span: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col_span: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerLine {
    pub bbox: Rect,
    pub direction: Direction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Baseline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_angle: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paragraph_break: Option<bool>,
    pub words: Vec<LayerWord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerWord {
    #[serde(skip)]
    pub confidence: f64,
    pub text: String,
    pub bbox: Rect,
    pub direction: Direction,
    pub space_after: bool,
}

impl Layer {
    pub fn words(&self) -> impl Iterator<Item = &LayerWord> {
        self.blocks
            .iter()
            .flat_map(|b| &b.lines)
            .flat_map(|l| &l.words)
    }

    /// Only pass a nonempty layer to the replacement writer.
    pub fn into_replacement(self) -> Option<Self> {
        let any = self.words().next().is_some();
        any.then_some(self)
    }

    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .flat_map(|b| &b.lines)
            .map(|l| {
                let mut line = String::new();
                for w in &l.words {
                    line.push_str(&w.text);
                    if w.space_after {
                        line.push(' ')
                    }
                }
                line.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub(crate) fn reindex(&mut self) {
        let mut words = self
            .blocks
            .iter_mut()
            .flat_map(|b| &mut b.lines)
            .flat_map(|l| &mut l.words)
            .rev();
        if let Some(last) = words.next() {
            last.space_after = false
        }
        for w in words {
            w.space_after = true
        }
    }
    pub(crate) fn pixels(&self, [l, t, r, b]: Rect) -> Rect {
        [
            l * self.raster_width_px,
            t * self.raster_height_px,
            r * self.raster_width_px,
            b * self.raster_height_px,
        ]
    }

    pub fn filter_picture_lines(&mut self) {
        let label = |c| letter(c) || number(c);
        self.blocks.retain_mut(|block| {
            block.lines.retain(|line| {
                let words = &line.words;
                words.iter().any(|w| w.text.contains(label))
                    && words.iter().map(|w| w.confidence).sum::<f64>() >= 62. * words.len() as f64
            });
            !block.lines.is_empty()
        });
        self.reindex();
    }

    pub fn filter_painted(&mut self, boxes: &[Rect]) {
        // Only the covered share of the word counts. A mark that lies inside a
        // word says nothing about the word itself.
        self.drop_words(boxes, |word| {
            let painted = covered(word, boxes);
            painted > 0. && painted / area(word) >= 0.35
        });
    }

    /// On a page that can be read only in part, `boxes` can hold single letters
    /// of a word whose others are unreadable. The word stays as it is on the
    /// page, so OCR must not add it again. A raised mark is no letter of it.
    pub fn filter_partly_read(&mut self, boxes: &[Rect]) {
        self.drop_words(boxes, |word| {
            let slack = (word[3] - word[1]) * 0.15;
            boxes.iter().any(|b| {
                b[1] <= word[1] + slack
                    && b[3] >= word[3] - slack
                    && (word[0]..=word[2]).contains(&((b[0] + b[2]) * 0.5))
            })
        });
    }

    fn drop_words(&mut self, boxes: &[Rect], known: impl Fn(Rect) -> bool) {
        if boxes.is_empty() {
            return;
        }
        let (w, h) = (self.raster_width_px, self.raster_height_px);
        let (matrix, width, height) = if let Some(m) = self.preprocess_inverse {
            (
                m,
                self.rendered_width_px.unwrap_or(w),
                self.rendered_height_px.unwrap_or(h),
            )
        } else {
            ([1., 0., 0., 1., 0., 0.], w, h)
        };
        let [a, b, c, d, e, f] = matrix;
        self.blocks.retain_mut(|block| {
            block.lines.retain_mut(|line| {
                line.words.retain(|word| {
                    let [l, t, r, bot] = word.bbox;
                    let rect = [(l, t), (l, bot), (r, t), (r, bot)]
                        .into_iter()
                        .map(|(x, y)| {
                            let u = ((a * x + c * y + e) / width).clamp(0., 1.);
                            let v = ((b * x + d * y + f) / height).clamp(0., 1.);
                            [u, v, u, v]
                        })
                        .reduce(union)
                        .unwrap();
                    !known(rect)
                });
                !line.words.is_empty()
            });
            !block.lines.is_empty()
        });
        self.reindex();
    }
}

/// Area of `rect` that `boxes` cover together, without counting text painted
/// twice in the same place (shadows, simulated bold) twice.
fn covered(rect: Rect, boxes: &[Rect]) -> f64 {
    let clips: Vec<Rect> = boxes
        .iter()
        .filter(|&&b| intersection(rect, b) > 0.)
        .map(|b| {
            [
                b[0].max(rect[0]),
                b[1].max(rect[1]),
                b[2].min(rect[2]),
                b[3].min(rect[3]),
            ]
        })
        .collect();
    let mut xs: Vec<f64> = clips.iter().flat_map(|b| [b[0], b[2]]).collect();
    xs.sort_by(f64::total_cmp);
    xs.windows(2)
        .map(|x| {
            let mut column: Vec<_> = clips
                .iter()
                .filter(|b| b[0] <= x[0] && b[2] >= x[1])
                .map(|b| (b[1], b[3]))
                .collect();
            column.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut end = f64::NEG_INFINITY;
            let height: f64 = column
                .into_iter()
                .map(|(top, bottom)| {
                    let new = (bottom - top.max(end)).max(0.);
                    end = end.max(bottom);
                    new
                })
                .sum();
            (x[1] - x[0]) * height
        })
        .sum()
}

pub fn normalize_micro(text: &str, lang: Option<&str>) -> String {
    if !text.contains('µ') {
        return text.into();
    }
    let mut result = String::new();
    let mut start = 0;
    for (end, c) in text
        .char_indices()
        .filter(|&(_, c)| !letter(c) && !mark(c))
        .chain([(text.len(), ' ')])
    {
        let run = &text[start..end];
        let mut letters = run.chars().filter(|&c| c != 'µ' && !mark(c)).peekable();
        let greek = if letters.peek().is_none() {
            lang.and_then(Script::language) == Some(Script::Greek)
        } else {
            letters.all(|c| c.script() == UnicodeScriptId::Greek)
        };
        if greek {
            result.push_str(&run.replace('µ', "μ"))
        } else {
            result.push_str(run)
        }
        if end < text.len() {
            result.push(c)
        }
        start = end + c.len_utf8();
    }
    result
}

/// Apply edits in recognition order before dropping out-of-raster or painted
/// words. Use `Layer::into_replacement` after any layout or table processing.
pub fn build(pages: &[Page], r: &Raster, edits: &Edits, painted: &[Rect]) -> Layer {
    let rendered = r.rendered_width_px.zip(r.rendered_height_px);
    let mut layer = Layer {
        raster_width_px: r.width,
        raster_height_px: r.height,
        rendered_width_px: rendered.map(|x| x.0),
        rendered_height_px: rendered.map(|x| x.1),
        preprocess_inverse: r.preprocess_inverse,
        blocks: vec![],
    };
    let clamp = |[l, t, x, y]: Rect| {
        let b = [l.max(0.), t.max(0.), x.min(r.width), y.min(r.height)];
        (area(b) > 0.).then_some(b)
    };
    let mut ordinal = 0;
    for b in pages.iter().flat_map(|p| &p.blocks) {
        let mut block = LayerBlock::default();
        let mut header = true;
        let mut caption = true;
        for p in &b.paragraphs {
            let mut new_paragraph = !block.lines.is_empty();
            for l in &p.lines {
                let mut words = vec![];
                for w in &l.words {
                    let raw = edits.get(&ordinal).unwrap_or(&w.text);
                    ordinal += 1;
                    let Some(bbox) = clamp(w.bbox) else { continue };
                    let mut text = normalize_micro(raw, w.lang.as_deref());
                    text.retain(|c| !c.is_control());
                    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
                    if !text.is_empty() {
                        words.push(LayerWord {
                            confidence: w.confidence,
                            text: text.into(),
                            bbox,
                            direction: w.direction,
                            space_after: true,
                        })
                    }
                }
                if words.is_empty() {
                    continue;
                }
                header &= l.kind == "header";
                caption &= l.kind == "caption";
                let bbox = clamp(l.bbox)
                    .unwrap_or_else(|| words.iter().map(|w| w.bbox).reduce(union).unwrap());
                block.lines.push(LayerLine {
                    bbox,
                    direction: l.direction,
                    baseline: l.baseline,
                    text_angle: l.text_angle,
                    paragraph_break: new_paragraph.then_some(true),
                    words,
                });
                new_paragraph = false;
            }
        }
        if !block.lines.is_empty() {
            block.role = if header {
                Some("heading".into())
            } else if caption {
                Some("caption".into())
            } else {
                None
            };
            layer.blocks.push(block)
        }
    }
    if painted.is_empty() {
        layer.reindex()
    } else {
        layer.filter_painted(painted)
    }
    layer
}
